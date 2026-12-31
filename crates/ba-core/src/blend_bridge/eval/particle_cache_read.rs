//! Read embedded PTCacheMem and disk point caches through one sparse sampler.
use super::{Alive, MAX_PARTICLES, Particle, psys_frand, track};
use anyhow::{Context, Result, ensure};
use ba_blend::{Value, mesh::cache, scene::Object};
use glam::{Quat, Vec3};
use std::path::{Path, PathBuf};

const BAKED: i64 = 1;
const OUTDATED: i64 = 2;
const DISK: i64 = 1 << 6;
const EXTERNAL: i64 = 1 << 9;
const MAX_FRAMES: usize = 100_000;

pub(crate) fn cache_storage(system: Value<'_>) -> Option<Value<'_>> {
    system.follow("pointcache").or_else(|| system.list("ptcaches").next()).filter(|cache| {
        let flags = cache.int("flag");
        flags & (BAKED | DISK | EXTERNAL) != 0
            || flags & OUTDATED == 0 && cache.ptr("mem_cache.first") != 0
    })
}

pub(super) fn cache_is_authoritative(cache: Value<'_>) -> bool {
    cache.int("flag") & (BAKED | EXTERNAL) != 0
}

pub fn from_cache(
    system: Value<'_>, part: Value<'_>, cache: Value<'_>, frame: f32, source: (&Object, &Path),
) -> Result<Option<Vec<Particle>>> {
    from_cache_indexed(system, part, cache, frame, source)
        .map(|rows| rows.map(|rows| rows.into_iter().map(|(_, p)| p).collect()))
}

type Rows = Vec<(usize, CachedParticle)>;

#[derive(Clone, Copy)]
struct CachedParticle {
    particle: Particle,
    has_velocity: bool,
    has_size: bool,
    has_times: bool,
}

#[derive(Default)]
struct Channels {
    position: Vec3,
    velocity: Option<Vec3>,
    rotation: Option<[f32; 4]>,
    angular: Option<Vec3>,
    size: Option<f32>,
    times: Option<Vec3>,
    boid: Option<(Vec3, f32, i16)>,
}

struct SampleSettings {
    seed: i64,
    track_rotation: bool,
    start: f32,
    end: f32,
    count: f32,
    lifetime: f32,
    randlife: f32,
    size: f32,
    randsize: f32,
    boid_health: f32,
}

impl SampleSettings {
    fn new(system: Value<'_>, part: Value<'_>) -> Self {
        Self {
            seed: system.int("seed"),
            track_rotation: part.int("flag") & (1 << 9) != 0,
            start: part.float("sta"),
            end: part.float("end"),
            count: part.int("totpart").max(1) as f32,
            lifetime: part.float("lifetime"),
            randlife: part.float("randlife"),
            size: part.float("size"),
            randsize: part.float("randsize"),
            boid_health: part.follow("boids").map_or(0., |b| b.float("health")),
        }
    }
}

fn sample(settings: &SampleSettings, index: usize, row: Channels) -> Option<CachedParticle> {
    if !row.position.is_finite() || index >= MAX_PARTICLES { return None; }
    let index = index as u32;
    let velocity = row.velocity.filter(|v| v.is_finite());
    let rotation = row.rotation.and_then(|[w, x, y, z]| {
        let q = Quat::from_xyzw(x, y, z, w);
        let len_sq = q.length_squared();
        // A stored unit rotation is the exact simulated state.
        (len_sq.is_finite() && len_sq > 1e-20)
            .then(|| if (len_sq - 1.).abs() < 1e-6 { q } else { q.normalize() })
    }).unwrap_or_else(|| {
        if settings.track_rotation { track(velocity.unwrap_or(Vec3::ZERO)) }
        else { Quat::IDENTITY }
    });
    let times = row.times.filter(|t| t.is_finite() && t.y >= t.x);
    let (birth, death) = if let Some(t) = times { (t.x, t.y) } else {
        let birth = settings.start + (settings.end - settings.start) * (index as f32 / settings.count);
        (birth, birth + settings.lifetime * (1. - settings.randlife * psys_frand(settings.seed, index + 21)))
    };
    let size = row.size.filter(|s| s.is_finite());
    let (boid_acceleration, boid_health, boid_mode) = row.boid.unwrap_or((Vec3::ZERO, settings.boid_health, 0));
    Some(CachedParticle {
        has_velocity: velocity.is_some(),
        has_size: size.is_some(),
        has_times: times.is_some(),
        particle: Particle {
            index,
            position: row.position,
            velocity: velocity.unwrap_or(Vec3::ZERO),
            rotation,
            angular: row.angular.filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO),
            boid_acceleration, boid_health, boid_mode,
            boid_ground: 0,
            boid_down: -(rotation * Vec3::Z),
            boid_wander: Vec3::ZERO,
            sph_density: 0.,
            birth, death,
            size: size.unwrap_or_else(|| settings.size * (1. - settings.randsize * psys_frand(settings.seed, index + 1))),
            alive: Alive::Alive,
        },
    })
}

impl CachedParticle {
    fn at(mut self, frame: f32) -> Particle {
        self.particle.alive = if frame < self.particle.birth { Alive::Unborn }
            else if frame >= self.particle.death { Alive::Dead } else { Alive::Alive };
        self.particle
    }

    fn interpolate(mut self, other: Self, start: f32, end: f32, frame: f32, timestep: f32) -> Self {
        let a = &mut self.particle;
        let b = other.particle;
        if !self.has_times && other.has_times {
            (a.birth, a.death) = (b.birth, b.death);
        }
        let start = start.max(a.birth).min(a.death);
        let end = end.max(a.birth).min(a.death);
        if end > start {
            let t = ((frame - start) / (end - start)).clamp(0.0, 1.0);
            let dt = (end - start) * timestep;
            if self.has_velocity && other.has_velocity {
                let t2 = t * t;
                let k = 6. * (t2 - t) / dt;
                let velocity = (a.position - b.position) * k
                    + a.velocity * (3. * t2 - 4. * t + 1.)
                    + b.velocity * (3. * t2 - 2. * t);
                a.position = hermite(a, &b, t, dt);
                a.velocity = velocity;
            } else {
                a.velocity = if dt != 0.0 { (b.position - a.position) / dt } else { Vec3::ZERO };
                a.position = a.position.lerp(b.position, t);
            }
            a.rotation = a.rotation.slerp(b.rotation, t).normalize();
            a.angular = a.angular.lerp(b.angular, t);
            a.boid_down = -(a.rotation * Vec3::Z);
            a.size = match (self.has_size, other.has_size) {
                (true, true) => a.size + (b.size - a.size) * t,
                (false, true) => b.size,
                _ => a.size,
            };
        }
        self
    }
}

fn hermite(a: &Particle, b: &Particle, t: f32, dt: f32) -> Vec3 {
    let t2 = t * t;
    let t3 = t2 * t;
    a.position * (2. * t3 - 3. * t2 + 1.)
        + a.velocity * (dt * (t3 - 2. * t2 + t))
        + b.position * (-2. * t3 + 3. * t2)
        + b.velocity * (dt * (t3 - t2))
}

struct Disk<'a> {
    cache: Value<'a>,
    owner: &'a Object,
    dir: &'a Path,
    discovered: std::collections::BTreeMap<i32, PathBuf>,
}

impl<'a> Disk<'a> {
    fn new(cache: Value<'a>, owner: &'a Object, dir: &'a Path) -> Result<Self> {
        ensure!(crate::blend_bridge::eval::external_reads_allowed(), "external particle cache reads are disabled in file scripts");
        let mut discovered = std::collections::BTreeMap::new();
        let stored_document = cache.file().ids("GLOB").next().is_some_and(|g| {
            [g.string("filepath"), g.string("filename")].iter().any(|path| path.ends_with(".blend"))
        });
        // Blender leaves FileGlobal paths empty. In that case identify a local
        // cache by the emitter name and cache index, confined to the scene root.
        if !stored_document && cache.int("flag") & EXTERNAL == 0 {
            crate::blend_bridge::note_external_lookup();
            let root = dir.canonicalize()?;
            let mut base = crate::blend_bridge::eval::cache_geometry::c_string(cache, "name");
            if base.is_empty() {
                use std::fmt::Write;
                for byte in owner.name.bytes() { let _ = write!(base, "{byte:02X}"); }
            }
            base.push('_');
            let suffix = format!("_{:02}.bphys", cache.int("index").max(0));
            let mut dirs = crate::blend_bridge::external_read_dir(&root)?.filter_map(Result::ok)
                .filter_map(|entry| {
                    if !entry.file_name().to_string_lossy().starts_with("blendcache_") { return None; }
                    let dir = entry.path().canonicalize().ok()?;
                    (dir.starts_with(&root) && dir.is_dir()).then_some(dir)
                }).collect::<Vec<_>>();
            dirs.sort_unstable();
            dirs.dedup();
            for dir in dirs {
                let frames = crate::blend_bridge::external_read_dir(&dir)?.filter_map(Result::ok).filter_map(|entry| {
                    let name = entry.file_name();
                    let frame = name.to_str()?.strip_prefix(&base)?.strip_suffix(&suffix)?.parse().ok()?;
                    let path = entry.path().canonicalize().ok()?;
                    (path.starts_with(&dir) && path.is_file()).then_some((frame, path))
                }).collect::<std::collections::BTreeMap<_, _>>();
                if !frames.is_empty() {
                    ensure!(discovered.is_empty(), "ambiguous local particle point cache");
                    discovered = frames;
                }
            }
        }
        Ok(Self { cache, owner, dir, discovered })
    }

    fn read(&self, system: Value<'_>, part: Value<'_>, frame: i32) -> Option<Rows> {
        let decode = |path: &Path| {
            let bytes = crate::blend_bridge::eval::cache_geometry::read_external_cache(path)?;
            let data = cache::parse_bphys_particles(&bytes)?;
            if data.totpoint > MAX_PARTICLES { return None; }
            if data.totpoint == 0 { return Some(Vec::new()); }
            let locs = data.locations.as_ref()?;
            let mut rows = Vec::with_capacity(data.totpoint);
            let settings = SampleSettings::new(system, part);
            for (i, &position) in locs.iter().enumerate() {
                let index = data.indices.as_ref().map_or(i, |v| v[i] as usize);
                let row = Channels {
                    position: position.into(),
                    velocity: data.velocities.as_ref().map(|v| v[i].into()),
                    rotation: data.rotations.as_ref().map(|v| v[i]),
                    angular: data.avelocities.as_ref().map(|v| v[i].into()),
                    size: data.sizes.as_ref().map(|v| v[i]),
                    times: data.times.as_ref().map(|v| v[i].into()),
                    boid: data.boids.as_ref().map(|rows| {
                        let b = rows[i];
                        (b.acceleration.into(), b.health, b.mode)
                    }),
                };
                if let Some(sample) = sample(&settings, index, row) { rows.push((index, sample)); }
            }
            Some(sort_rows(rows))
        };
        crate::blend_bridge::eval::cache_geometry::candidate_point_cache_paths(self.cache, self.owner, self.dir, None, frame)
            .iter().find_map(|path| decode(path))
            .or_else(|| self.discovered.get(&frame).and_then(|path| decode(path)))
    }
}

fn bounds(cache: Value<'_>) -> (i32, i32, i32) {
    let start = i32::try_from(cache.int("startframe")).unwrap_or(1);
    let end = i32::try_from(cache.int("endframe")).unwrap_or(250).max(start);
    let step = i32::try_from(cache.int("step")).unwrap_or(1).max(1);
    (start, end, step)
}

pub(crate) fn from_cache_indexed(
    system: Value<'_>, part: Value<'_>, cache: Value<'_>, frame: f32, source: (&Object, &Path),
) -> Result<Option<Vec<(usize, Particle)>>> {
    ensure!(frame.is_finite(), "invalid particle cache frame");
    let authoritative = cache_is_authoritative(cache);
    match sample_cache(system, part, cache, frame, source) {
        Ok(None) if authoritative => anyhow::bail!("missing particle point cache frame"),
        Err(_) if !authoritative => Ok(None),
        result => result,
    }
}

fn sample_cache(
    system: Value<'_>, part: Value<'_>, cache: Value<'_>, frame: f32, (owner, dir): (&Object, &Path),
) -> Result<Option<Vec<(usize, Particle)>>> {
    let flags = cache.int("flag");
    let baked = flags & BAKED != 0;
    let authoritative = cache_is_authoritative(cache);
    let (start, end, step) = bounds(cache);
    let lookup = frame.clamp(start as f32, end as f32);
    let (left, right) = if flags & (DISK | EXTERNAL) != 0 {
        let disk = Disk::new(cache, owner, dir)?;
        let floor = lookup.floor() as i32;
        let ceil = lookup.ceil() as i32;
        let read = |f| disk.read(system, part, f).map(|rows| (f as f32, rows));
        if floor == ceil && let Some((_, rows)) = read(floor) {
            return Ok(Some(rows.into_iter().map(|(id, p)| (id, p.at(frame))).collect()));
        }
        if !disk.discovered.is_empty() {
            (
                disk.discovered.range(start..=floor).rev().find_map(|(&f, _)| read(f)),
                disk.discovered.range(ceil..=end).find_map(|(&f, _)| read(f)),
            )
        } else {
            let offset = (i64::from(floor) - i64::from(start)) / i64::from(step) * i64::from(step);
            let aligned = i64::from(start) + offset;
            let step = i64::from(step);
            let left = read(floor).or_else(|| {
                std::iter::successors(Some(aligned), |&f| Some(f - step))
                    .take_while(|&f| f >= i64::from(start)).take(MAX_FRAMES)
                    .filter(|&f| f != i64::from(floor)).find_map(|f| read(f as i32))
            });
            let right = (ceil != floor).then(|| read(ceil)).flatten().or_else(|| {
                std::iter::successors(Some(aligned + step), |&f| Some(f + step))
                    .take_while(|&f| f <= i64::from(end)).take(MAX_FRAMES)
                    .filter(|&f| f != i64::from(ceil)).find_map(|f| read(f as i32))
            }).or_else(|| (end > ceil).then(|| read(end)).flatten());
            (left, right)
        }
    } else {
        ensure!(baked || flags & OUTDATED == 0, "outdated particle point cache");
        let mut left = None;
        let mut right = None;
        for entry in embedded(cache) {
            let t = entry.int("frame") as f32;
            if t <= lookup && left.is_none_or(|(f, _)| f < t) { left = Some((t, entry)); }
            if t > lookup && right.is_none_or(|(f, _)| f > t) { right = Some((t, entry)); }
            if t == lookup { right = None; break; }
        }
        if !authoritative && left.is_none_or(|(t, _)| t < lookup) && right.is_none() {
            return Ok(None);
        }
        if !authoritative && left.is_none() { right = None; }
        let decode = |(t, entry)| embedded_frame(system, part, entry).map(|rows| (t, rows));
        (left.map(decode).transpose()?, right.map(decode).transpose()?)
    };
    if !authoritative && left.as_ref().is_none_or(|(t, _)| *t < lookup) && right.is_none() {
        return Ok(None);
    }
    Ok(match (left, right) {
        (Some((start, left)), Some((end, right))) if start < lookup && lookup < end => {
            let timestep = part.float("timetweak") * 0.04;
            Some(merge_frames(left, right, start, end, lookup, frame, timestep))
        }
        (Some((_, rows)), _) | (None, Some((_, rows))) => {
            Some(rows.into_iter().map(|(id, p)| (id, p.at(frame))).collect())
        }
        (None, None) => None,
    })
}

fn union_len(left: &Rows, right: &Rows) -> usize {
    let (Some(&(lo, _)), Some(&(hi, _)), Some(&(rlo, _)), Some(&(rhi, _))) =
        (left.first(), left.last(), right.first(), right.last())
    else { return left.len() + right.len(); };
    if hi < rlo || rhi < lo {
        return left.len() + right.len();
    }
    if hi - lo + 1 == left.len() && rhi - rlo + 1 == right.len() {
        return hi.max(rhi) - lo.min(rlo) + 1;
    }

    let mut common = 0;
    let mut j = 0;
    for &(id, _) in left {
        while j < right.len() && right[j].0 < id { j += 1; }
        if j == right.len() { break; }
        if right[j].0 == id { common += 1; j += 1; }
    }
    left.len() + right.len() - common
}

fn merge_frames(
    left: Rows, right: Rows, start: f32, end: f32, lookup: f32, frame: f32, timestep: f32,
) -> Vec<(usize, Particle)> {
    let mut out = Vec::with_capacity(union_len(&left, &right));
    let mut right = right.into_iter().peekable();
    for (id, a) in left {
        while right.peek().is_some_and(|(j, _)| *j < id) {
            let (id, p) = right.next().unwrap();
            out.push((id, p.at(frame)));
        }
        let a = if right.peek().is_some_and(|(j, _)| *j == id) {
            a.interpolate(right.next().unwrap().1, start, end, lookup, timestep)
        } else { a };
        out.push((id, a.at(frame)));
    }
    out.extend(right.map(|(id, p)| (id, p.at(frame))));
    out
}

fn embedded(cache: Value<'_>) -> impl Iterator<Item = Value<'_>> {
    cache.list("mem_cache").take(MAX_FRAMES).filter(|v| v.ty() == "PTCacheMem")
}

fn sort_rows(mut rows: Rows) -> Rows {
    if rows.windows(2).any(|p| p[0].0 >= p[1].0) {
        rows.sort_unstable_by_key(|(id, _)| *id);
        rows.dedup_by_key(|(id, _)| *id);
    }
    rows
}

fn embedded_frame(system: Value<'_>, part: Value<'_>, entry: Value<'_>) -> Result<Rows> {
    let n = usize::try_from(entry.int("totpoint"))?;
    ensure!(n <= MAX_PARTICLES, "particle cache row count exceeds evaluation limit");
    if n == 0 { return Ok(Vec::new()); }
    let endian = entry.header().endian;
    let mask = entry.int("data_types");
    let channel = |i: usize, size: usize| -> Result<Option<&[u8]>> {
        if mask & (1 << i) == 0 { return Ok(None); }
        let bytes = entry.field("data").and_then(|v| v.at(i)).and_then(|v| v.data(""))
            .context("missing particle cache channel")?;
        ensure!(bytes.len() >= n * size, "short particle cache channel");
        Ok(Some(bytes))
    };
    let index = channel(0, 4)?;
    let location = channel(1, 12)?.context("missing particle cache positions")?;
    let velocity = channel(2, 12)?;
    let rotation = channel(3, 16)?;
    let angular = channel(4, 12)?;
    let size = channel(5, 4)?;
    let times = channel(6, 12)?;
    let boids = channel(7, 20)?;
    let float = |bytes: &[u8], offset| endian.f32(bytes[offset..offset + 4].try_into().unwrap());
    let vec3 = |bytes: &[u8], offset| Vec3::new(float(bytes, offset), float(bytes, offset + 4), float(bytes, offset + 8));
    let settings = SampleSettings::new(system, part);
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let id = index.map_or(i, |v| endian.u32(v[i * 4..i * 4 + 4].try_into().unwrap()) as usize);
        let row = Channels {
            position: vec3(location, i * 12),
            velocity: velocity.map(|v| vec3(v, i * 12)),
            rotation: rotation.map(|v| std::array::from_fn(|j| float(v, i * 16 + j * 4))),
            angular: angular.map(|v| vec3(v, i * 12)),
            size: size.map(|v| float(v, i * 4)),
            times: times.map(|v| vec3(v, i * 12)),
            boid: boids.map(|v| {
                let p = i * 20;
                (vec3(v, p + 4), float(v, p), endian.u16(v[p + 18..p + 20].try_into().unwrap()) as i16)
            }),
        };
        if let Some(sample) = sample(&settings, id, row) { rows.push((id, sample)); }
    }
    Ok(sort_rows(rows))
}

pub(super) fn visit_history(
    system: Value<'_>, part: Value<'_>, cache: Value<'_>, (owner, dir): (&Object, &Path),
    mut visit: impl FnMut(f32, usize, Particle) -> Result<()>,
) -> Result<()> {
    let mut collect = |frame: i32, rows: Rows| -> Result<()> {
        // Non-positive cache records carry metadata rather than path keys.
        if frame <= 0 { return Ok(()); }
        let frame = frame as f32;
        for (id, row) in rows { visit(frame, id, row.at(frame))?; }
        Ok(())
    };
    if cache.int("flag") & (DISK | EXTERNAL) != 0 {
        let (start, end, step) = bounds(cache);
        let disk = Disk::new(cache, owner, dir)?;
        let frames: Box<dyn Iterator<Item = i32>> = if disk.discovered.is_empty() {
            Box::new((start..=end).step_by(step as usize))
        } else {
            Box::new(disk.discovered.range(start..=end).map(|(&f, _)| f))
        };
        for frame in frames.take(MAX_FRAMES) {
            if let Some(rows) = disk.read(system, part, frame) { collect(frame, rows)?; }
        }
    } else {
        for entry in embedded(cache) {
            let frame = i32::try_from(entry.int("frame"))?;
            collect(frame, embedded_frame(system, part, entry)?)?;
        }
    }
    Ok(())
}

pub(super) fn sample_history(track: &[(f32, Particle)], frame: f32, timestep: f32) -> Vec3 {
    if track.len() == 1 { return track[0].1.position; }
    let hi = track.partition_point(|&(t, _)| t < frame).clamp(1, track.len() - 1);
    let (start, a) = track[hi - 1];
    let (end, b) = track[hi];
    // PathCache uses the original cache-key times, including extrapolation
    // from the last two samples to the path's end. State playback clamps to
    // the particle lifetime instead.
    let t = (frame - start) / (end - start);
    hermite(&a, &b, t, (end - start) * timestep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_cache_merge_matches_interpolation_and_union_order() {
        let settings = SampleSettings {
            seed: 14, track_rotation: true, start: 1., end: 6., count: 12.,
            lifetime: 32., randlife: 0.4, size: 0.6, randsize: 0.2, boid_health: 1.,
        };
        let rows = |ids: &[usize], x: f32| ids.iter().map(|&id| {
            (id, sample(&settings, id, Channels {
                position: Vec3::new(x, id as f32, 0.),
                velocity: Some(Vec3::new(x + 2., 0., 0.)),
                size: Some(x / 10.),
                times: (id == 4).then_some(Vec3::new(1., 20., 0.)),
                ..Channels::default()
            }).unwrap())
        }).collect::<Rows>();

        for (left, right) in [
            (rows(&[1, 3, 4, 6], 1.), rows(&[0, 4, 7, 8], 8.)),
            (rows(&[1, 2, 3], 1.), rows(&[2, 3, 4, 5], 8.)),
            (rows(&[1, 2], 1.), rows(&[4, 5], 8.)),
            (rows(&[], 1.), rows(&[4, 5], 8.)),
        ] {
            let union = left.iter().chain(&right).map(|(i, _)| *i).collect::<std::collections::BTreeSet<_>>();
            let actual = merge_frames(left.clone(), right.clone(), 2., 7., 4.5, 4.5, 0.04);
            assert_eq!(actual.len(), union.len());
            assert_eq!(actual.capacity(), union.len());
            for (&id, (index, actual)) in union.iter().zip(&actual) {
                let l = left.iter().find(|p| p.0 == id).map(|p| p.1);
                let r = right.iter().find(|p| p.0 == id).map(|p| p.1);
                let expected = match (l, r) {
                    (Some(a), Some(b)) => a.interpolate(b, 2., 7., 4.5, 0.04),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => unreachable!(),
                }.at(4.5);
                assert_eq!(*index, id);
                assert_eq!(actual.alive, expected.alive);
                assert_eq!(actual.position.to_array().map(f32::to_bits), expected.position.to_array().map(f32::to_bits));
                assert_eq!(actual.velocity.to_array().map(f32::to_bits), expected.velocity.to_array().map(f32::to_bits));
                assert_eq!(actual.rotation.to_array().map(f32::to_bits), expected.rotation.to_array().map(f32::to_bits));
                assert_eq!(actual.size.to_bits(), expected.size.to_bits());
            }
        }
    }
}

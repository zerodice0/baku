//! Rigid-body point cache serialization and metadata. This module does not open cache files.
use super::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value;
use glam::{Mat4, Quat, Vec3};
use std::collections::{BTreeMap, HashSet};

const CHANNELS: i64 = (1 << 1) | (1 << 3);
pub(super) fn owned_frames(cache: Value<'_>) -> HashSet<u64> {
    let mut old = HashSet::new();
    for frame in cache.list("mem_cache") {
        old.insert(frame.old());
        if let Some(data) = frame.field("data") {
            for i in 0..8 {
                let address = data.at(i).map_or(0, |v| v.ptr(""));
                if address != 0 {
                    old.insert(address);
                }
            }
        }
        for extra in frame.list("extradata") {
            old.insert(extra.old());
            if extra.ptr("data") != 0 {
                old.insert(extra.ptr("data"));
            }
        }
    }
    old
}

fn transform(rows: [[f64; 4]; 4]) -> Result<(Vec3, Quat)> {
    let mat = Mat4::from_cols_array_2d(&std::array::from_fn(|col| {
        std::array::from_fn(|row| rows[row][col] as f32)
    }));
    if !mat.is_finite() || mat.determinant().abs() < 1e-15 {
        return Err(ShimError::value(
            "non-finite or singular rigid-body point cache sample",
        ));
    }
    let (_, q, p) = mat.to_scale_rotation_translation();
    Ok((p, q.normalize()))
}

impl NativeEngine {
    pub fn rigid_disk_frame(
        body_order: &[Option<String>],
        sample: usize,
        samples: &BTreeMap<String, Vec<[[f64; 4]; 4]>>,
    ) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(20 + body_order.len() * 28);
        data.extend_from_slice(b"BPHYSICS");
        for value in [6, body_order.len() as u32, CHANNELS as u32] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        for name in body_order {
            let (p, q) = if let Some(name) = name {
                let rows = samples
                    .get(name)
                    .and_then(|rows| rows.get(sample))
                    .ok_or_else(|| {
                        ShimError::missing(format!("Object '{name}': no rigid-body cache sample"))
                    })?;
                transform(*rows)?
            } else {
                (Vec3::ZERO, Quat::IDENTITY)
            };
            for value in [p.x, p.y, p.z, q.w, q.x, q.y, q.z] {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        Ok(data)
    }

    pub fn rigid_stamp_disk_cache(
        &mut self,
        name: &str,
        path: &str,
        index: i64,
        first: i32,
        last: i32,
        points: usize,
        external: bool,
    ) -> Result<()> {
        let scene = self.active_scene()?;
        let world = self
            .ptr(scene, "rigidbody_world")?
            .ok_or_else(|| ShimError::missing("no rigid-body world"))?;
        let cache = self
            .ptr(world, "point_cache")?
            .ok_or_else(|| ShimError::missing("no rigid-body point cache"))?;
        self.writable(cache)?;
        let old = owned_frames(self.value(cache)?);
        self.edit(|e| {
            for block in old {
                e.delete(Key::data(scene.old(), block))?;
            }
            for field in ["mem_cache.first", "mem_cache.last"] {
                e.ptr(cache.key, field, 0)?;
            }
            for (field, value) in [
                ("flag", 1 | 4 | 64 | (i64::from(external) << 9) | (1 << 14)),
                ("index", index),
                ("startframe", i64::from(first)),
                ("endframe", i64::from(last)),
                ("step", 1),
                ("last_exact", i64::from(last)),
                ("simframe", i64::from(last)),
                ("totpoint", points as i64),
            ] {
                e.int(cache.key, field, value)?;
            }
            for (field, text) in [("name", name), ("path", path)] {
                let dest = e.field(cache.key, field)?;
                if text.len() >= dest.len() {
                    return Err(ShimError::range(format!("rigid cache {field} is too long")));
                }
                dest.fill(0);
                dest[..text.len()].copy_from_slice(text.as_bytes());
            }
            Ok(())
        })
    }

    pub fn rigid_store_cache(
        &mut self,
        body_order: &[Option<String>],
        frames: &[i32],
        samples: &BTreeMap<String, Vec<[[f64; 4]; 4]>>,
    ) -> Result<()> {
        let scene = self.active_scene()?;
        let world = self
            .ptr(scene, "rigidbody_world")?
            .ok_or_else(|| ShimError::missing("no rigid-body world"))?;
        let cache = self
            .ptr(world, "point_cache")?
            .ok_or_else(|| ShimError::missing("no rigid-body point cache"))?;
        self.rigid_store_cache_for(cache, body_order, frames, samples, true, false)
    }

    pub(crate) fn rigid_store_cache_for(
        &mut self, cache: Handle, body_order: &[Option<String>], frames: &[i32],
        samples: &BTreeMap<String, Vec<[[f64; 4]; 4]>>, bake: bool, preserve_range: bool,
    ) -> Result<()> {
        self.writable(cache)?;
        let raw = self.value(cache)?;
        if body_order.is_empty() || frames.is_empty()
            || frames.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(ShimError::range(
                "Invalid frame range or body count for an embedded rigid-body point cache",
            ));
        }
        let tracks = body_order
            .iter()
            .map(|name| {
                name.as_ref()
                    .map(|name| {
                        samples
                            .get(name)
                            .filter(|track| track.len() == frames.len())
                            .ok_or_else(|| {
                                ShimError::missing(format!(
                                    "Object '{name}': no complete rigid-body cache samples"
                                ))
                            })
                    })
                    .transpose()
            })
            .collect::<Result<Vec<_>>>()?;
        let old = owned_frames(raw);
        let flags = (raw.int("flag") & !(1 | 2 | 8 | (1 << 8))) | 4 | i64::from(bake);
        self.edit(|e| {
            let owner = cache.owner();
            let header = e.file.header();
            if header.pointer_size != 8 || header.endian != ba_blend::Endian::Little {
                return Err(ShimError::unsupported(
                    "rigid-body cache writing requires a little-endian, 64-bit Blender file",
                ));
            }
            for block in old {
                e.delete(Key::data(owner, block))?;
            }
            for field in ["mem_cache.first", "mem_cache.last"] {
                e.ptr(cache.key, field, 0)?;
            }
            let mut positions = Vec::with_capacity(tracks.len() * 12);
            let mut rotations = Vec::with_capacity(tracks.len() * 16);
            for (index, &number) in frames.iter().enumerate() {
                let memory = e.add(owner, "PTCacheMem", 1)?;
                e.int(memory, "frame", number.into())?;
                e.int(memory, "totpoint", tracks.len() as i64)?;
                e.int(memory, "data_types", CHANNELS)?;
                positions.clear();
                rotations.clear();
                for track in &tracks {
                    let (p, q) = match track {
                        Some(track) => transform(track[index])?,
                        None => (Vec3::ZERO, Quat::IDENTITY), // unused slot for non-mesh collection members
                    };
                    positions.extend(p.to_array().into_iter().flat_map(f32::to_le_bytes));
                    rotations.extend([q.w, q.x, q.y, q.z].into_iter().flat_map(f32::to_le_bytes));
                }
                let a = e.raw(owner, &positions)?.old();
                let b = e.raw(owner, &rotations)?.old();
                let data = e.field(memory, "data")?;
                data[8..16].copy_from_slice(&a.to_le_bytes());
                data[24..32].copy_from_slice(&b.to_le_bytes());
                e.push(cache.key, "mem_cache", memory)?;
            }
            let first = i64::from(frames[0]);
            let last = i64::from(*frames.last().unwrap());
            e.int(cache.key, "flag", flags)?;
            if !preserve_range {
                e.int(cache.key, "startframe", first)?;
                e.int(cache.key, "endframe", last)?;
            }
            e.int(cache.key, "step", 1)?;
            e.int(cache.key, "last_exact", last)?;
            e.int(cache.key, "simframe", last)?;
            e.int(cache.key, "totpoint", tracks.len() as i64)?;
            Ok(())
        })
    }
}

//! Blender rigid-body point cache playback, including document-relative `.bphys` files.
use super::{FRAME_LIMIT, Pose, input_worlds};
use ba_blend::{Blend, Value, scene::Object};
use glam::{Mat4, Quat, Vec3};
use std::{
    collections::HashMap,
    io::Read,
    path::{Component, Path, PathBuf},
};

pub(super) const CACHE_BAKED: i64 = 1;
pub(super) const CACHE_DISK: i64 = (1 << 6) | (1 << 9);
const EXTERNAL: i64 = 1 << 9;
const CHANNELS: i64 = (1 << 1) | (1 << 3);

#[derive(Clone, Copy)]
struct Frame<'a> {
    number: i32,
    positions: &'a [u8],
    rotations: &'a [u8],
}
impl<'a> Frame<'a> {
    fn new(value: Value<'a>, bodies: usize) -> Option<Self> {
        if value.int("data_types") != CHANNELS || value.int("totpoint") != bodies as i64 {
            return None;
        }
        let data = value.field("data")?;
        let positions = data.at(1)?.data("")?.get(..bodies.checked_mul(12)?)?;
        let rotations = data.at(3)?.data("")?.get(..bodies.checked_mul(16)?)?;
        let number = value.int("frame").try_into().ok()?;
        if !(0..=FRAME_LIMIT).contains(&number) {
            return None;
        }
        Some(Self {
            number,
            positions,
            rotations,
        })
    }
    fn pose(self, index: usize) -> Option<Pose> {
        let [x, y, z] = self
            .positions
            .get(index * 12..index * 12 + 12)?
            .as_chunks::<4>()
            .0
            .try_into()
            .ok()?;
        let [w, qx, qy, qz] = self
            .rotations
            .get(index * 16..index * 16 + 16)?
            .as_chunks::<4>()
            .0
            .try_into()
            .ok()?;
        let p = Vec3::new(
            f32::from_le_bytes(x),
            f32::from_le_bytes(y),
            f32::from_le_bytes(z),
        );
        let q = Quat::from_xyzw(
            f32::from_le_bytes(qx),
            f32::from_le_bytes(qy),
            f32::from_le_bytes(qz),
            f32::from_le_bytes(w),
        );
        (p.is_finite() && q.length_squared().is_finite() && q.length_squared() > 1e-12).then(|| {
            Pose {
                p,
                q: q.normalize(),
            }
        })
    }
}

type DiskFrame = Vec<([f32; 3], [f32; 4])>;

fn disk_folder(
    cache: Value<'_>,
    document_dir: &Path,
    stem: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let external = cache.int("flag") & EXTERNAL != 0;
    let relative = if external {
        let saved = cache.string("path");
        saved.strip_prefix("//").unwrap_or(&saved).to_string()
    } else if let Some(stem) = stem.and_then(std::ffi::OsStr::to_str) {
        format!("blendcache_{stem}")
    } else {
        let global = cache.file().ids("GLOB").next()?;
        let filepath = global.string("filepath");
        let name = if filepath.is_empty() {
            global.string("filename")
        } else {
            filepath
        };
        let basename = name.rsplit(['/', '\\']).next()?;
        let stem = Path::new(basename).file_stem()?.to_str()?;
        format!("blendcache_{stem}")
    };
    let relative = Path::new(&relative);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    crate::blend_bridge::note_external_lookup();
    let root = document_dir.canonicalize().ok()?;
    let folder = root.join(relative).canonicalize().ok()?;
    (folder.starts_with(root) && folder.is_dir()).then_some(folder)
}

fn disk_frame(cache: Value<'_>, folder: &Path, frame: i32, bodies: usize) -> Option<DiskFrame> {
    let name = cache.string("name");
    if name.contains(['/', '\\', ':']) {
        return None;
    }
    let index = cache.int("index");
    let filename = if index < 0 && cache.int("flag") & EXTERNAL != 0 {
        format!("{name}_{frame:06}.bphys")
    } else {
        format!("{name}_{frame:06}_{:02}.bphys", index.max(0))
    };
    let candidate = folder.join(filename);
    super::super::eval::cache_geometry::note_external_cache(&candidate);
    let path = crate::blend_bridge::external_path(&candidate).ok()?;
    let metadata = path.symlink_metadata().ok()?;
    // Blender emits two channels, each sized by ZSTD_compressBound.
    let bound = |width: usize| {
        let bytes = bodies.checked_mul(width)?;
        bytes.checked_add(bytes >> 8)?.checked_add((131_072usize.saturating_sub(bytes)) >> 11)
    };
    let limit = 30usize.checked_add(bound(12)?)?.checked_add(bound(16)?)? as u64;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    std::fs::File::open(path.as_ref()).ok()?.take(limit + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > limit {
        return None;
    }
    ba_blend::mesh::cache::parse_rigid_bphys(&data, bodies)
}

fn disk_pose(frame: Option<&[([f32; 3], [f32; 4])]>, i: usize) -> Option<Pose> {
    let &(p, [w, x, y, z]) = frame?.get(i)?;
    let q = Quat::from_xyzw(x, y, z, w);
    let len = q.length_squared();
    (len.is_finite() && len > 1e-12).then(|| Pose {
        p: Vec3::from_array(p),
        q: q.normalize(),
    })
}

pub(super) fn sample(
    file: &Blend<'_>,
    dir: &Path,
    stem: Option<&std::ffi::OsStr>,
    objects: &[Object],
    body_order: &[Value<'_>],
    children: &super::CompoundChildren<'_>,
    cache: Value<'_>,
    requests: &[i32],
    constrained: bool,
    warnings: &mut Vec<String>,
    emit: &mut impl FnMut(i32, &[(u64, Mat4)]),
) {
    let Some(first) = body_order.first() else {
        return;
    };
    let warn = |warnings: &mut Vec<String>, message: &str| {
        warnings.push(format!(
            "Object '{}': rigid-body cache {message}",
            first.id_name()
        ))
    };
    let disk = cache.int("flag") & CACHE_DISK != 0;
    let directory = if disk {
        let Some(dir) = disk_folder(cache, dir, stem) else {
            warn(
                warnings,
                "directory is missing or outside the document directory",
            );
            return;
        };
        Some(dir)
    } else {
        None
    };
    let mut frames = Vec::new();
    if !disk {
        for memory in cache.list("mem_cache") {
            let Some(frame) = Frame::new(memory, body_order.len()) else {
                warn(warnings, "has malformed position or rotation channels");
                return;
            };
            frames.push(frame);
        }
        if frames.is_empty() {
            warn(warnings, "has no embedded frames");
            return;
        }
    }
    frames.sort_unstable_by_key(|f| f.number);
    let animated = constrained || file.ids("OB").any(|o| o.ptr("adt") != 0);
    let actions: Vec<_> = if animated {
        file.actions().collect()
    } else {
        Vec::new()
    };
    let stacks = ba_anim::fmodifier::stacks(file, &actions);
    let mut results = Vec::new();
    let mut worlds = HashMap::new();
    for &requested in requests {
        let start = cache
            .int("startframe")
            .clamp(-i64::from(FRAME_LIMIT), i64::from(FRAME_LIMIT)) as i32;
        let end = cache
            .int("endframe")
            .clamp(i64::from(start), i64::from(FRAME_LIMIT)) as i32;
        let mut disk_frames = None;
        let mut embedded = None;
        let factor = if let Some(directory) = &directory {
            let step = cache.int("step").clamp(1, i64::from(FRAME_LIMIT)) as i32;
            let requested = requested.clamp(start, end);
            let lower = start + (requested - start) / step * step;
            let upper = (lower + step).min(end);
            let at = |frame| disk_frame(cache, directory, frame, body_order.len());
            if requested > start {
                let a = at(lower);
                let b = (requested != lower && upper != lower)
                    .then(|| at(upper))
                    .flatten();
                if a.is_none() && b.is_none() {
                    warn(
                        warnings,
                        &format!("frame {requested} is missing or invalid"),
                    );
                }
                disk_frames = Some((a, b));
            }
            if upper == lower {
                0.
            } else {
                (requested - lower) as f32 / (upper - lower) as f32
            }
        } else {
            let index = frames.partition_point(|sample| sample.number < requested);
            let a = frames[index.saturating_sub(1).min(frames.len() - 1)];
            let b = frames[index.min(frames.len() - 1)];
            embedded = Some((a, b));
            if a.number == b.number {
                0.
            } else {
                ((requested - a.number) as f32 / (b.number - a.number) as f32).clamp(0., 1.)
            }
        };
        if animated || worlds.is_empty() {
            worlds = input_worlds(file, dir, objects, requested as f32, constrained, warnings);
        }
        results.clear();
        for (i, &object) in body_order.iter().enumerate() {
            let Some(&world) = worlds.get(&object.old()) else {
                continue;
            };
            let settings = object.follow("rigidbody_object");
            let use_physics = requested > start
                && settings.is_some_and(|body| {
                    if body.int("type") != 0 {
                        return false;
                    }
                    let mut kinematic = body.int("flag") & 1 != 0;
                    if object.ptr("adt") != 0 {
                        let values = super::animation_values(
                            file,
                            object,
                            &actions,
                            &stacks,
                            requested as f32,
                            warnings,
                        );
                        if let Some(value) = super::channel(&values, "rigid_body", "kinematic") {
                            kinematic = value != 0.;
                        }
                    }
                    !kinematic
                });
            let mut transform = world;
            if use_physics {
                let (a, b) = if let Some((a, b)) = embedded {
                    (a.pose(i), b.pose(i))
                } else if let Some((a, b)) = &disk_frames {
                    (disk_pose(a.as_deref(), i), disk_pose(b.as_deref(), i))
                } else {
                    (None, None)
                };
                if let (Some(p0), Some(p1), Some((_, scale))) =
                    (a.or(b), b.or(a), Pose::matrix(world))
                {
                    transform = Pose {
                        p: p0.p.lerp(p1.p, factor),
                        q: p0.q.slerp(p1.q, factor),
                    }
                    .scaled(scale);
                } else {
                    warnings.push(format!("Object '{}': rigid-body cache has an invalid transform at frame {requested}",object.id_name()));
                }
            }
            results.push((object.old(), transform));
        }
        super::compound_poses(children, &worlds, &mut results);
        emit(requested, &results);
    }
}

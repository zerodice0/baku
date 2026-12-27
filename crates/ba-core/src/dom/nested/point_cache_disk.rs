use super::{Handle, NativeEngine, Result, ShimError};
use std::path::{Path, PathBuf};

pub(super) type DiskOutput<'a> = dyn FnMut(&Path, &[u8]) -> Result<()> + 'a;

pub(super) struct DiskCache {
    dir: PathBuf,
    name: String,
    pub index: i64,
}

impl DiskCache {
    pub fn path(&self, frame: i64) -> PathBuf {
        self.dir.join(format!("{}_{frame:06}_{:02}.bphys", self.name, self.index))
    }
}

impl NativeEngine {
    pub(super) fn disk_point_cache(&self, cache: Handle) -> Result<DiskCache> {
        let value = self.value(cache)?;
        let owner = self.value(self.point_cache_owner(cache)?)?;
        let file = self.file_path();
        let path = Path::new(&file);
        let stem = path.file_stem().and_then(|stem| stem.to_str())
            .ok_or_else(|| ShimError::value("Save the .blend file before using disk point caches"))?;
        if !path.is_absolute() || path.extension().is_none_or(|ext| ext != "blend") {
            return Err(ShimError::value("Save the .blend file before using disk point caches"));
        }
        let dir = path.with_file_name(format!("blendcache_{stem}"));
        let mut name = value.string("name").to_owned();
        if name.is_empty() && owner.ty() != "Scene" {
            use std::fmt::Write;
            for byte in owner.id_name().bytes() { let _ = write!(&mut name, "{byte:02X}"); }
        }
        if name.contains(['/', '\\', ':']) {
            return Err(ShimError::value("Invalid point cache name"));
        }
        let index = value.int("index");
        let index = if index >= 0 { index } else {
            let mut indexes = Vec::new();
            let mut take = |v: Option<ba_blend::Value<'_>>| {
                if let Some(v) = v.filter(|v| v.old() != cache.old()) { indexes.push(v.int("index")); }
            };
            for particle in owner.list("particlesystem") {
                for v in particle.list("ptcaches") { take(Some(v)); }
                take(particle.follow("pointcache"));
            }
            if let Some(soft) = owner.follow("soft") {
                let soft = soft.follow("shared").unwrap_or(soft);
                for v in soft.list("ptcaches") { take(Some(v)); }
                take(soft.follow("pointcache"));
            }
            for m in owner.list("modifiers") {
                for v in m.list("ptcaches") { take(Some(v)); }
                take(m.follow("point_cache"));
                if let Some(canvas) = m.follow("canvas") {
                    for surface in canvas.list("surfaces") {
                        for v in surface.list("ptcaches") { take(Some(v)); }
                        take(surface.follow("pointcache"));
                    }
                }
            }
            indexes.sort_unstable();
            let mut free = 0;
            for index in indexes {
                if index == free { free += 1; }
                if index > free { break; }
            }
            free
        };
        Ok(DiskCache { dir, name, index })
    }
}

pub(super) fn header(out: &mut Vec<u8>, kind: u32, count: usize, mask: u32) {
    out.extend_from_slice(b"BPHYSICS");
    for n in [kind, count as u32, mask] { out.extend_from_slice(&n.to_le_bytes()); }
}

/// Blender's per-channel format also accepts compression mode 0 (unfiltered bytes).
pub(super) fn frame<'a>(out: &mut Vec<u8>, kind: u32, count: usize, mask: u32, channels: impl IntoIterator<Item = &'a [u8]>) {
    out.clear();
    header(out, kind | (1 << 16), count, mask);
    for channel in channels {
        out.push(0);
        out.extend_from_slice(channel);
    }
}

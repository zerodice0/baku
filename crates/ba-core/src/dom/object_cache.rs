use super::{Handle, Key, NativeEngine, Result};

impl NativeEngine {
    /// `BKE_ptcache_update_info` of a point cache kept in memory; a disk or external cache
    /// keeps the description stored with it.
    pub fn point_cache_info(&self, cache: Handle) -> Result<String> {
        let value = self.value(cache)?;
        let flag = value.int("flag");
        const OUTDATED: i64 = 1 << 1;
        const DISK_CACHE: i64 = 1 << 6;
        const FRAMES_SKIPPED: i64 = 1 << 8;
        const EXTERNAL: i64 = 1 << 9;
        if flag & (DISK_CACHE | EXTERNAL) != 0 {
            return Ok(value.string("info").to_owned());
        }
        let dna = value.file().dna();
        let size = |name: &str| dna.find(name).and_then(|sdna| dna.structure(sdna)).map_or(0, |s| s.size as u64);
        // `ptcache_data_size` by `BPHYS_DATA_*`, and `ptcache_extra_datasize`.
        let data_sizes = [4, 12, 12, 16, 12, 4, 12, size("BoidData")];
        let extra_sizes = [0, size("ParticleSpring"), 12];
        let (mut frames, mut bytes) = (0_u64, 0_u64);
        for memory in value.list("mem_cache") {
            let points = memory.int("totpoint").max(0) as u64;
            let types = memory.int("data_types");
            bytes += data_sizes.iter().enumerate().filter(|(i, _)| types & (1 << i) != 0).map(|(_, s)| points * s).sum::<u64>();
            for extra in memory.list("extradata") {
                let kind = usize::try_from(extra.int("type")).unwrap_or(0);
                bytes += extra.int("totdata").max(0) as u64 * extra_sizes.get(kind).copied().unwrap_or(0) + size("PTCacheExtra");
            }
            bytes += size("PTCacheMem");
            frames += 1;
        }
        let digits = frames.to_string();
        let mut grouped = String::new();
        for (i, digit) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(digit);
        }
        // `BLI_str_format_byte_unit`, base 2.
        let mut converted = bytes as f64;
        let mut order = 0_usize;
        while converted >= 1024. && order < 5 {
            converted /= 1024.;
            order += 1;
        }
        let mut amount = format!("{converted:.*}", order.saturating_sub(1));
        if amount.contains('.') {
            amount.truncate(amount.trim_end_matches('0').trim_end_matches('.').len());
        }
        let memory = format!("{grouped} frames in memory ({amount} {})", ["B", "KiB", "MiB", "GiB", "TiB", "PiB"][order]);
        Ok(if flag & OUTDATED != 0 {
            format!("{memory}, cache is outdated!")
        } else if flag & FRAMES_SKIPPED != 0 {
            format!("{memory}, not exact since frame {}", value.int("last_exact"))
        } else {
            format!("{memory}.")
        })
    }

    pub fn object_cache_layer_add(&mut self, cache: Handle, path: &str) -> Result<bool> {
        self.writable(cache)?;
        let path = &path[..path.floor_char_boundary(1023)];
        let mut count = 0;
        for layer in self.value(cache)?.list("layers") {
            if layer.string("filepath") == path { return Ok(false); }
            count += 1;
        }
        self.edit(|e| {
            let layer = e.add(cache.owner(), "CacheFileLayer", 1)?;
            e.string(layer, "filepath", path)?;
            e.push(cache.key, "layers", layer)?;
            e.int(cache.key, "active_layer", count + 1)
        })?;
        Ok(true)
    }

    pub fn object_cache_layer_remove(&mut self, cache: Handle) -> Result<()> {
        self.writable(cache)?;
        let record = self.value(cache)?;
        let row = usize::try_from(record.int("active_layer") - 1).ok()
            .and_then(|i| record.list("layers").nth(i)).map(|layer| Key::data(cache.owner(), layer.old()));
        self.edit(|e| {
            e.int(cache.key, "active_layer", 0)?;
            if let Some(row) = row {
                e.unlink(cache.key, "layers", row)?;
                e.delete(row)?;
            }
            Ok(())
        })
    }

    pub fn object_cache_layer_move(&mut self, cache: Handle, direction: isize) -> Result<Option<bool>> {
        self.writable(cache)?;
        let record = self.value(cache)?;
        let Ok(index) = usize::try_from(record.int("active_layer") - 1) else { return Ok(None); };
        let mut rows = record.list("layers").map(|r| Key::data(cache.owner(), r.old())).collect::<Vec<_>>();
        if index >= rows.len() { return Ok(None); }
        let Some(next) = index.checked_add_signed(direction).filter(|&i| i < rows.len()) else { return Ok(Some(false)); };
        if index == next { return Ok(Some(false)); }
        rows.swap(index, next);
        self.edit(|e| {
            e.ptr(cache.key, "layers.first", rows.first().map_or(0, |k| k.old()))?;
            e.ptr(cache.key, "layers.last", rows.last().map_or(0, |k| k.old()))?;
            for i in index.min(next).saturating_sub(1)..=(index.max(next) + 1).min(rows.len() - 1) {
                e.ptr(rows[i], "prev", i.checked_sub(1).map_or(0, |j| rows[j].old()))?;
                e.ptr(rows[i], "next", rows.get(i + 1).map_or(0, |k| k.old()))?;
            }
            e.int(cache.key, "active_layer", (next + 1) as i64)
        })?;
        Ok(Some(true))
    }

    pub fn object_cache_store_paths(&mut self, cache: Handle, paths: &[String]) -> Result<()> {
        self.value(cache)?;
        let old = self.value(cache)?.list("object_paths").collect::<Vec<_>>();
        if old.iter().map(|p| p.string("path")).eq(paths.iter().map(String::as_str)) {
            return Ok(());
        }
        let old = old.into_iter().map(|p| Key::data(cache.owner(), p.old())).collect::<Vec<_>>();
        self.edit(|e| {
            e.ptr(cache.key, "object_paths.first", 0)?;
            e.ptr(cache.key, "object_paths.last", 0)?;
            for key in &old { e.delete(*key)?; }
            for path in paths {
                let key = e.add(cache.owner(), "CacheObjectPath", 1)?;
                e.string(key, "path", path)?;
                e.push(cache.key, "object_paths", key)?;
            }
            Ok(())
        })
    }
}

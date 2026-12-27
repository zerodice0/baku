//! Blender's `clean_paths` pass for native file reads. There is no path
//! rewriting on an in-memory checkpoint/undo restore.

use super::Blend;
use crate::{Result, Value};
use std::collections::BTreeMap;
use std::ops::Range;

const SEPARATOR: u8 = std::path::MAIN_SEPARATOR as u8;
const OTHER: u8 = if cfg!(windows) { b'/' } else { b'\\' };

#[derive(Default)]
struct Paths(Vec<Range<usize>>);

impl Paths {
    fn add(&mut self, start: usize, bytes: &[u8]) {
        let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
        let bytes = &bytes[..end];
        let skip = if cfg!(windows) {
            bytes.len().min(2)
        } else if bytes.starts_with(b"\\\\?\\") {
            4
        } else if bytes.starts_with(b"\\\\") {
            2
        } else {
            0
        };
        let bytes = &bytes[skip..];
        if bytes.contains(&OTHER) {
            let start = start + skip;
            self.0.push(start..start + bytes.len());
        }
    }

    fn fixed(&mut self, v: Value<'_>, field: &str) {
        if let Some(p) = v.field(field).filter(|p| !p.is_pointer()) {
            self.add(p.block_start() + p.offset(), p.bytes());
        }
    }

    fn allocated(&mut self, v: Value<'_>, field: &str) {
        if let Some(block) = v.block(v.ptr(field)) {
            self.add(block.start, v.file().payload(block));
        }
    }

    fn record(&mut self, v: Value<'_>) {
        match v.ty() {
            "Image" if matches!(v.int("source"), 1..=3 | 6) => self.fixed(v, "name"),
            "Library" if v.ptr("packedfile") == 0 => self.fixed(v, "name"),
            "bSound" | "MovieClip" | "VFont" => self.fixed(v, "name"),
            "CacheFile" | "Volume" | "MeshCacheModifierData" => self.fixed(v, "filepath"),
            "LibraryWeakReference" => self.fixed(v, "library_filepath"),
            "Camera" => self.fixed(v, "custom_filepath"),
            "CustomDataExternal" => self.fixed(v, "filename"),
            "Text" => self.allocated(v, "name"),
            "Scene" => self.fixed(v, "r.pic"),
            "FluidDomainSettings" => self.fixed(v, "cache_directory"),
            "FluidsimSettings" => self.fixed(v, "surfdataPath"),
            "OceanModifierData" => self.fixed(v, "cachepath"),
            "NodeShaderTexIES" | "NodeShaderScript" if v.int("mode") == 1 => {
                self.fixed(v, "filepath");
            }
            "bNodeSocketValueString" if v.int("subtype") == 1 => self.fixed(v, "value"),
            "NodesModifierData" => {
                const CUSTOM_PATH: i64 = 1 << 1;
                let mut shared = false;
                for bake in v.array("bakes").take(v.int("bakes_num").max(0) as usize) {
                    if bake.int("flag") & CUSTOM_PATH != 0 {
                        self.allocated(bake, "directory");
                    } else {
                        shared = true;
                    }
                }
                if shared {
                    self.allocated(v, "simulation_bake_directory");
                }
            }
            "Sequence" if matches!(v.int("type"), 0 | 3 | 4 | 5) => {
                if let Some(data) = v.follow("data").or_else(|| v.follow("strip")) {
                    self.fixed(data, "dir");
                    // `BKE_BPATH_FOREACH_PATH_SKIP_MULTIFILE` only visits the first image.
                    if v.int("type") != 5
                        && let Some(element) = data.follow("stripdata")
                    {
                        self.fixed(element, "name");
                    }
                }
            }
            _ => {} // PointCache is excluded by BKE_BPATH_FOREACH_PATH_SKIP_MULTIFILE.
        }
    }
}

impl Blend<'_> {
    /// Replace path separators in saved file paths without rebuilding the ID
    /// layout or touching string datablocks that merely contain a slash.
    pub fn clean_file_paths(&mut self) -> Result<bool> {
        let mut paths = Paths::default();
        for block in self.blocks() {
            if let Some(v) = Value::new(self, block, 0) {
                paths.record(v);
            }
        }
        if paths.0.is_empty() {
            return Ok(false);
        }
        // Only the blocks holding a rewritten path are copied: the rest of a mapped file stays
        // shared with it.
        let mut patches = BTreeMap::new();
        let blocks = self.blocks();
        for range in paths.0 {
            let block = &blocks[blocks.partition_point(|b| b.start <= range.start) - 1];
            let data = patches.entry(block.start).or_insert_with(|| self.payload(block).to_vec());
            for byte in &mut data[range.start - block.start..range.end - block.start] {
                if *byte == OTHER {
                    *byte = SEPARATOR;
                }
            }
        }
        *self = self.with_block_overrides(patches)?;
        Ok(true)
    }
}

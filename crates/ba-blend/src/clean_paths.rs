//! Blender's `clean_paths` pass for native file reads. There is no path
//! rewriting on an in-memory checkpoint/undo restore.

use super::Blend;
use crate::{Result, Value};
use std::collections::BTreeMap;
use std::ops::Range;

const SEPARATOR: u8 = std::path::MAIN_SEPARATOR as u8;
const OTHER: u8 = if cfg!(windows) { b'/' } else { b'\\' };

#[derive(Clone, Copy)]
enum PathKind {
    Fixed(&'static str),
    Image,
    Library,
    Text,
    Shader,
    Socket,
    NodesModifier,
    Sequence,
}

impl PathKind {
    fn for_type(name: &str) -> Option<Self> {
        Some(match name {
            "bSound" | "MovieClip" | "VFont" => Self::Fixed("name"),
            "CacheFile" | "Volume" | "MeshCacheModifierData" => Self::Fixed("filepath"),
            "LibraryWeakReference" => Self::Fixed("library_filepath"),
            "Camera" => Self::Fixed("custom_filepath"),
            "CustomDataExternal" => Self::Fixed("filename"),
            "Scene" => Self::Fixed("r.pic"),
            "FluidDomainSettings" => Self::Fixed("cache_directory"),
            "FluidsimSettings" => Self::Fixed("surfdataPath"),
            "OceanModifierData" => Self::Fixed("cachepath"),
            "Image" => Self::Image,
            "Library" => Self::Library,
            "Text" => Self::Text,
            "NodeShaderTexIES" | "NodeShaderScript" => Self::Shader,
            "bNodeSocketValueString" => Self::Socket,
            "NodesModifierData" => Self::NodesModifier,
            "Sequence" => Self::Sequence,
            _ => return None, // PointCache is skipped by BKE_BPATH_FOREACH_PATH_SKIP_MULTIFILE.
        })
    }
}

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

    fn record(&mut self, kind: PathKind, v: Value<'_>) {
        match kind {
            PathKind::Fixed(field) => self.fixed(v, field),
            PathKind::Image if matches!(v.int("source"), 1..=3 | 6) => self.fixed(v, "name"),
            PathKind::Library if v.ptr("packedfile") == 0 => self.fixed(v, "name"),
            PathKind::Text => self.allocated(v, "name"),
            PathKind::Shader if v.int("mode") == 1 => self.fixed(v, "filepath"),
            PathKind::Socket if v.int("subtype") == 1 => self.fixed(v, "value"),
            PathKind::NodesModifier => {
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
            PathKind::Sequence if matches!(v.int("type"), 0 | 3 | 4 | 5) => {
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
            _ => {}
        }
    }
}

impl Blend<'_> {
    /// Replace path separators in saved file paths without rebuilding the ID
    /// layout or touching string datablocks that merely contain a slash.
    pub fn clean_file_paths(&mut self) -> Result<bool> {
        let kinds: Vec<_> = self.dna().structures().iter()
            .map(|st| PathKind::for_type(&st.name)).collect();
        let mut paths = Paths::default();
        for block in self.blocks() {
            if let Some(&Some(kind)) = kinds.get(block.sdna)
                && let Some(v) = Value::new(self, block, 0)
            {
                paths.record(kind, v);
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

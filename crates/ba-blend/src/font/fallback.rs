//! Blender's fallback for characters the built-in font lacks: the fonts in its
//! datafiles, searched like `blf_glyph_index_from_charcode`, when an install is
//! present.

use super::coverage::{BLOCKS, FACES};
use super::woff;
use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const DEFAULT_FONT: &str = "Inter.woff2";
const DEFAULT_MONO_FONT: &str = "DejaVuSansMono.woff2";

struct Fallback {
    path: PathBuf,
    monospaced: bool,
    /// Coverage of a shipped font; others are read from their `OS/2` table.
    coverage: Option<[u32; 4]>,
    data: OnceLock<Option<Arc<[u8]>>>,
}

impl Fallback {
    fn data(&self) -> Option<&Arc<[u8]>> {
        self.data
            .get_or_init(|| {
                let bytes = std::fs::read(&self.path).ok()?;
                woff::sfnt(&bytes).map(|data| Arc::from(&data[..]))
            })
            .as_ref()
    }

    fn covers(&self, bit: u8) -> bool {
        let coverage = self.coverage.unwrap_or_else(|| {
            self.data()
                .and_then(|d| FontRef::from_index(d, 0).ok())
                .and_then(|f| f.os2().ok())
                .map_or([0; 4], |t| {
                    [t.ul_unicode_range_1(), t.ul_unicode_range_2(), t.ul_unicode_range_3(), t.ul_unicode_range_4()]
                })
        });
        coverage[usize::from(bit >> 5)] & (1 << (bit % 32)) != 0
    }

    fn has(&self, ch: char) -> Option<Arc<[u8]>> {
        let data = self.data()?;
        let font = FontRef::from_index(data, 0).ok()?;
        font.charmap().map(ch).filter(|g| g.to_u32() != 0)?;
        Some(data.clone())
    }
}

/// Where an installed Blender keeps its `fonts` datafiles.
fn fonts_dir() -> Option<PathBuf> {
    let env = |name: &str, sub: &str| std::env::var_os(name).map(|v| PathBuf::from(v).join(sub));
    let bundled = std::env::current_exe().ok()
        .and_then(|p| p.parent()?.parent().map(|root| root.join("share/baku/fonts")));
    let mut roots: Vec<PathBuf> = [
        env("BAKU_DATAFILES", "fonts"),
        bundled,
        env("BLENDER_SYSTEM_DATAFILES", "fonts"),
        env("BLENDER_SYSTEM_RESOURCES", "datafiles/fonts"),
    ]
        .into_iter()
        .flatten()
        .collect();
    let mut bases = vec![PathBuf::from("/usr/share/blender"), PathBuf::from("/usr/local/share/blender")];
    if let Some(path) = std::env::var_os("PATH") {
        let found = std::env::split_paths(&path)
            .map(|d| d.join("blender"))
            .find(|p| p.is_file())
            .and_then(|p| p.canonicalize().ok());
        bases.extend(found.and_then(|p| p.parent().map(PathBuf::from)));
    }
    for base in bases {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        let mut versions: Vec<(Vec<u32>, PathBuf)> = entries
            .filter_map(|e| {
                let e = e.ok()?;
                let name = e.file_name().into_string().ok()?;
                let version: Option<Vec<u32>> = name.split('.').map(|p| p.parse().ok()).collect();
                Some((version?, e.path().join("datafiles/fonts")))
            })
            .collect();
        versions.sort();
        roots.extend(versions.into_iter().rev().map(|v| v.1));
    }
    roots.into_iter().find(|dir| dir.join(DEFAULT_FONT).is_file())
}

/// The fonts in Blender's load order: the default font, the default
/// monospaced font, then the rest of the directory.
fn stack() -> &'static [Fallback] {
    static STACK: OnceLock<Vec<Fallback>> = OnceLock::new();
    STACK.get_or_init(|| {
        let Some(dir) = fonts_dir() else {
            return Vec::new();
        };
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| {
                let n = n.to_ascii_lowercase();
                [".ttf", ".otf", ".woff", ".woff2"].iter().any(|ext| n.ends_with(ext))
            })
            .filter(|n| n != DEFAULT_FONT && n != DEFAULT_MONO_FONT)
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        [DEFAULT_FONT, DEFAULT_MONO_FONT]
            .into_iter()
            .map(str::to_owned)
            .chain(names)
            .map(|name| Fallback {
                path: dir.join(&name),
                monospaced: name == DEFAULT_MONO_FONT,
                coverage: FACES.iter().find(|f| f.0 == name).map(|f| f.1),
                data: OnceLock::new(),
            })
            .collect()
    })
}

fn coverage_bit(ch: char) -> Option<u8> {
    let code = u32::from(ch);
    let block = if code < 0x80 {
        BLOCKS.first()
    } else {
        let at = BLOCKS.partition_point(|b| b.1 < code);
        BLOCKS.get(at).filter(|b| b.0 <= code)
    };
    let bit = block.and_then(|b| u8::try_from(b.2).ok());
    bit.or((code > 0xFFFF).then_some(57))
}

/// Data of the first fallback font with a glyph for `ch`.
pub(super) fn font_with(ch: char) -> Option<Arc<[u8]>> {
    let bit = coverage_bit(ch);
    let preferred = stack()
        .iter()
        .filter(|f| !f.monospaced && bit.is_none_or(|b| f.covers(b)))
        .find_map(|f| f.has(ch));
    preferred.or_else(|| {
        let bit = bit?;
        stack().iter().filter(|f| !f.covers(bit)).find_map(|f| f.has(ch))
    })
}

//! Damaged copies of small layered-mesh files must behave the same whether the
//! open defers evaluation or reads everything: the same success or message, the
//! same first evaluation, and no panic, hang or runaway allocation.
//!
//! `BA_OPEN_FUZZ_CASES` raises the number of mutants per fixture.

use ba_blend::Blend;
use ba_core::dom::{
    Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine,
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};

/// Live and peak heap bytes of the whole test process.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    PEAK.fetch_max(LIVE.fetch_add(by, Relaxed) + by, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            LIVE.fetch_sub(layout.size(), Relaxed);
            grew(size);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The files are well under a megabyte, so this is far above any honest need.
const ALLOCATION_LIMIT: usize = 512 << 20;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

/// A 3x3 grid with two UV layers, a color layer, two materials and two vertex
/// groups, optionally with smooth faces or shape keys.
fn fixture(smooth: bool, shape_keys: bool) -> Vec<u8> {
    let mut engine = NativeEngine::new().unwrap();
    let positions: Vec<f32> = (0..16).flat_map(|i| [(i % 4) as f32, (i / 4) as f32, 0.]).collect();
    let faces: Vec<i32> = (0..9)
        .flat_map(|i| {
            let first = (i / 3) * 4 + i % 3;
            [first, first + 1, first + 5, first + 4]
        })
        .collect();
    engine.mesh_upload("Layered", &positions, &faces, &[4; 9], smooth).unwrap();
    let object = engine.find(Kind::Object, "Layered").unwrap();
    let uvs: Vec<f32> = (0..72).map(|i| (i % 7) as f32 / 8.).collect();
    for name in ["UVMap", "Second"] {
        engine
            .mesh_attribute_set(object, name, MeshAttributeDomain::Corner, MeshAttributeType::Float2,
                MeshAttributeValues::Floats(&uvs))
            .unwrap();
    }
    let colors: Vec<f32> = (0..64).map(|i| (i % 5) as f32 / 4.).collect();
    engine
        .mesh_attribute_set(object, "Col", MeshAttributeDomain::Point, MeshAttributeType::FloatColor,
            MeshAttributeValues::Floats(&colors))
        .unwrap();
    for name in ["A", "B"] {
        let material = engine.create(Kind::Material, name).unwrap();
        engine.append_material(object, material).unwrap();
    }
    let slots: Vec<i32> = (0..9).map(|i| i % 2).collect();
    engine
        .mesh_attribute_set(object, "material_index", MeshAttributeDomain::Face, MeshAttributeType::Int,
            MeshAttributeValues::Ints(&slots))
        .unwrap();
    let all: Vec<i32> = (0..16).collect();
    engine.vertex_group_assign(object, "All", &all, &[0.5; 16], 0).unwrap();
    engine.vertex_group_assign(object, "Some", &all[..5], &[0.25; 5], 0).unwrap();
    if shape_keys {
        engine.shape_key_add(object, "Basis", false).unwrap();
        engine.shape_key_add(object, "Key", false).unwrap();
    }
    engine.exact_save().to_vec()
}

#[derive(Clone, Copy)]
struct Span {
    /// Offset of the block header.
    head: usize,
    start: usize,
    len: usize,
    old: u64,
    mesh: bool,
}

struct Fixture {
    bytes: Vec<u8>,
    spans: Vec<Span>,
    mesh: Vec<usize>,
}

impl Fixture {
    fn new(bytes: Vec<u8>) -> Self {
        let blend = Blend::from_raw(bytes.clone()).unwrap();
        let head_size = blend.header().block_size();
        let mut in_mesh = false;
        let spans: Vec<Span> = blend
            .blocks()
            .iter()
            .map(|block| {
                if block.code != *b"DATA" {
                    in_mesh = &block.code[..2] == b"ME";
                }
                Span { head: block.start - head_size, start: block.start, len: block.len,
                    old: block.old, mesh: in_mesh }
            })
            .collect();
        let mesh = (0..spans.len()).filter(|&i| spans[i].mesh).collect();
        Self { bytes, spans, mesh }
    }

    fn span(&self, rng: &mut Rng) -> Span {
        if rng.below(5) != 0 {
            self.spans[self.mesh[rng.below(self.mesh.len())]]
        } else {
            self.spans[rng.below(self.spans.len())]
        }
    }

    fn word(&self, rng: &mut Rng) -> u32 {
        const WORDS: [u32; 20] = [
            0, 1, 2, 3, 4, 9, 12, 15, 16, 17, 36, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff,
            0x7fc0_0000, 0x7f80_0000, 0xff80_0000, 0x7149_f2ca, 0x4480_2000, 0x0001_0000,
        ];
        if rng.below(8) == 0 { rng.next() as u32 } else { WORDS[rng.below(WORDS.len())] }
    }

    fn address(&self, rng: &mut Rng) -> u64 {
        match rng.below(5) {
            0 => 0,
            1 => u64::MAX,
            2 => self.spans[rng.below(self.spans.len())].old.wrapping_add(8),
            3 => rng.next(),
            _ => self.span(rng).old,
        }
    }

    /// Change one thing inside the file without moving any block.
    fn damage(&self, bytes: &mut [u8], rng: &mut Rng) -> String {
        let span = self.span(rng);
        let at = |offset: usize, width: usize, bytes: &[u8]| offset + width <= bytes.len();
        match rng.below(10) {
            0 => {
                let offset = rng.below(bytes.len());
                bytes[offset] ^= 1 << rng.below(8);
                format!("bit at {offset}")
            }
            1 => {
                let offset = span.start + rng.below(span.len.max(1));
                if at(offset, 1, bytes) {
                    bytes[offset] = rng.next() as u8;
                }
                format!("byte at {offset} (block {:#x})", span.old)
            }
            2..=5 => {
                let offset = span.start + rng.below((span.len / 4).max(1)) * 4;
                let value = self.word(rng);
                if at(offset, 4, bytes) {
                    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                }
                format!("word {value:#x} at {offset} (block {:#x})", span.old)
            }
            6 | 7 => {
                let offset = span.start + rng.below((span.len / 8).max(1)) * 8;
                let value = self.address(rng);
                if at(offset, 8, bytes) {
                    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
                }
                format!("address {value:#x} at {offset} (block {:#x})", span.old)
            }
            _ => {
                // LargeBHead8: code, SDNA, old address, length, count.
                let (field, offset, width) =
                    [("code", 0, 4), ("sdna", 4, 4), ("old", 8, 8), ("len", 16, 8), ("count", 24, 8)]
                        [rng.below(5)];
                let value = match field {
                    "old" => self.address(rng),
                    "code" => u64::from(u32::from_le_bytes(
                        *[b"DATA", b"ME\0\0", b"OB\0\0", b"ENDB", b"DNA1"][rng.below(5)])),
                    "len" if rng.below(2) == 0 => (span.len as u64).wrapping_add(rng.below(17) as u64).wrapping_sub(8),
                    _ => u64::from(self.word(rng)),
                };
                bytes[span.head + offset..span.head + offset + width]
                    .copy_from_slice(&value.to_le_bytes()[..width]);
                format!("header {field} = {value:#x} (block {:#x})", span.old)
            }
        }
    }

    fn mutant(&self, seed: u64) -> (Vec<u8>, String) {
        let mut rng = Rng(seed);
        let mut bytes = self.bytes.clone();
        let what = match rng.below(20) {
            0 => {
                let len = rng.below(bytes.len());
                bytes.truncate(len);
                format!("truncated to {len}")
            }
            1 => {
                let span = self.span(&mut rng);
                bytes.drain(span.head..span.start + span.len);
                format!("dropped block {:#x}", span.old)
            }
            2 => {
                let span = self.span(&mut rng);
                let copy = bytes[span.head..span.start + span.len].to_vec();
                let after = self.span(&mut rng);
                let at = after.start + after.len;
                bytes.splice(at..at, copy);
                format!("repeated block {:#x} after {:#x}", span.old, after.old)
            }
            3 | 4 => {
                let count = 2 + rng.below(3);
                (0..count).map(|_| self.damage(&mut bytes, &mut rng)).collect::<Vec<_>>().join("; ")
            }
            _ => self.damage(&mut bytes, &mut rng),
        };
        (bytes, what)
    }
}

/// What an open and its first evaluation report.
#[derive(Debug, PartialEq)]
enum Outcome {
    Refused(String),
    Opened { objects: i32, evaluation: Result<(String, Vec<String>), String> },
    Panicked(String),
}

fn open(path: &Path, deferred: bool) -> Outcome {
    let run = || {
        let (opened, mut engine) = if deferred {
            let mut engine = NativeEngine::new().unwrap();
            (engine.file_open_reclaiming_evaluation(path), engine)
        } else {
            match NativeEngine::open(path) {
                Ok(engine) => (Ok(engine.document().ids("OB").count() as i32), engine),
                Err(error) => return Outcome::Refused(error.to_string()),
            }
        };
        match opened {
            Err(error) => Outcome::Refused(error.to_string()),
            Ok(objects) => Outcome::Opened {
                objects,
                evaluation: engine
                    .flush_deferred_eval()
                    .map(|()| (format!("{:?}", engine.snapshot().root()), engine.warnings().to_vec()))
                    .map_err(|error| error.to_string()),
            },
        }
    };
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|panic| {
        Outcome::Panicked(panic.downcast_ref::<String>().cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default())
    })
}

/// Run one open on its own thread so a hang or an allocation spike is reported.
fn checked_open(path: &Path, deferred: bool, what: &str) -> Outcome {
    let (sender, receiver) = mpsc::channel();
    let owned = PathBuf::from(path);
    let live = LIVE.load(Relaxed);
    PEAK.store(live, Relaxed);
    let thread = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || sender.send(open(&owned, deferred)))
        .unwrap();
    let outcome = receiver
        .recv_timeout(Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("open did not finish (deferred {deferred}): {what}"));
    thread.join().unwrap().unwrap();
    let grown = PEAK.load(Relaxed).saturating_sub(live);
    assert!(grown < ALLOCATION_LIMIT, "open allocated {grown} bytes (deferred {deferred}): {what}");
    outcome
}

#[test]
fn damaged_layered_files_open_the_same_deferred_or_not() {
    let cases: u64 = std::env::var("BA_OPEN_FUZZ_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(80);
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("mutant.blend");
    let mut differences = Vec::new();
    let previous = std::panic::take_hook();
    for (index, (smooth, shape_keys)) in [(false, false), (true, false), (false, true)].into_iter().enumerate() {
        let fixture = Fixture::new(fixture(smooth, shape_keys));
        std::fs::write(&path, &fixture.bytes).unwrap();
        // Shape keys also wait for the first geometry consumer.
        let mut engine = NativeEngine::new().unwrap();
        engine.file_open_reclaiming_evaluation(&path).unwrap();
        assert!(engine.has_deferred_eval());
        drop(engine);
        std::panic::set_hook(Box::new(|_| {}));
        for case in 0..cases {
            let seed = (index as u64) << 32 | case;
            let (bytes, what) = fixture.mutant(seed);
            std::fs::write(&path, &bytes).unwrap();
            let what = format!("smooth {smooth}, shape keys {shape_keys}, seed {seed:#x}: {what}");
            if std::env::var_os("BA_OPEN_FUZZ_TRACE").is_some() {
                eprintln!("{what}");
            }
            let full = checked_open(&path, false, &what);
            let deferred = checked_open(&path, true, &what);
            let equivalent = match (&full, &deferred) {
                (Outcome::Refused(expected), Outcome::Opened { evaluation: Err(actual), .. }) => expected == actual,
                _ => full == deferred,
            };
            if !equivalent || matches!(full, Outcome::Panicked(_)) {
                differences.push(format!("{what}\n  full:     {full:?}\n  deferred: {deferred:?}"));
            }
        }
        let _ = std::panic::take_hook();
    }
    std::panic::set_hook(previous);
    assert!(
        differences.is_empty(),
        "{} of the mutants differ:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

use ba_blend::codec::BlockPayload;
use ba_core::dom::media::{ImagePixels, decode_image_pixels};
use ba_imaging::view::ColorTransform;
use std::cell::RefCell;
use std::sync::Arc;

use super::pixels::{self, Data, Pixel, Shape};
use super::{Kernel, Step, point, spatial};

#[derive(Clone, Copy)]
pub(super) struct ImageEncoding {
    pub alpha_mode: i64,
    pub color: ColorTransform,
}

impl ImageEncoding {
    pub fn raster(self, data: ImagePixels) -> Result<Data<'static>, String> {
        let shape = Shape::new(data.width, data.height).map_err(|e| e.message)?;
        let mut pixels: Vec<Pixel> = bytemuck::allocation::try_cast_vec(data.rgba)
            .unwrap_or_else(|(_, pixels)| pixels.as_chunks::<4>().0.to_vec());
        pixels::flip_rows(shape, &mut pixels);
        Ok(self.top_down(shape, pixels))
    }

    fn top_down(self, shape: Shape, mut pixels: Vec<Pixel>) -> Data<'static> {
        // Decoded pixels are straight for a straight-alpha image. Blender's
        // reloaded ImBuf and its compositor texture both contain associated RGB.
        let straight = self.alpha_mode == 0;
        let opaque = self.alpha_mode == 3;
        if straight || opaque || !self.color.is_identity() {
            pixels::for_rows(shape, &mut pixels, |_, _, pixel| {
                let [r, g, b, alpha] = *pixel;
                let a = if opaque { 1. } else { alpha };
                let [r, g, b] = self.color.apply([r, g, b]);
                let scale = if straight { a } else { 1. };
                *pixel = [r * scale, g * scale, b * scale, a];
            });
        }
        Data::owned(shape, pixels)
    }
}

pub(super) struct PackedRaster {
    label: String,
    data: BlockPayload,
    size: usize,
    encoding: ImageEncoding,
    digest: blake3::Hash,
}

impl PackedRaster {
    pub fn new(label: String, data: BlockPayload, size: usize, encoding: ImageEncoding, space: &str) -> Self {
        let mut hash = blake3::Hasher::new();
        hash.update(b"packed-raster\0");
        hash.update(&encoding.alpha_mode.to_le_bytes());
        hash.update(space.as_bytes());
        hash.update(&[0]);
        hash.update(&data[..size]);
        Self { label, data, size, encoding, digest: hash.finalize() }
    }

    pub fn load(&self) -> Result<Data<'static>, Arc<str>> {
        let result = super::super::timed_render_phase("decode", || {
            let source = &self.data[..self.size];
            if let Some(([w, h], pixels)) = ba_imaging::exr_io::decode_uncompressed_exr_rgba(source, isize::MAX as usize) {
                return Ok(self.encoding.top_down(Shape { w, h }, pixels));
            }
            decode_image_pixels(source).map_err(|err| err.to_string())
                .and_then(|pixels| self.encoding.raster(pixels))
        });
        result.map_err(|err| format!("{}: {err}", self.label).into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Candidate {
    pub index: usize,
    file: u64,
    digest: blake3::Hash,
}

thread_local! {
    static LAST_STAGE: RefCell<Option<(Candidate, Data<'static>)>> = const { RefCell::new(None) };
}

impl Candidate {
    pub fn compile(steps: &[Step], used: &[usize], roots: &[usize], file: u64) -> Option<Self> {
        // Reuse only stages whose entire input has a stable value key. Render passes,
        // untracked external files and context-dependent operations don't have one.
        let mut keys: Vec<Option<(blake3::Hash, bool)>> = Vec::with_capacity(steps.len());
        let mut candidate = None;
        for (index, step) in steps.iter().enumerate() {
            let digest = if used[index] == 0 { None } else { (|| {
                let mut hash = blake3::Hasher::new();
                match step {
                    Step::PackedImage(raster) => return Some((raster.digest, false)),
                    Step::Constant(p) => {
                        hash.update(b"constant");
                        for v in p { hash.update(&v.to_bits().to_le_bytes()); }
                    }
                    Step::Cast(_, from, to) => {
                        hash.update(b"cast");
                        hash.update(&[*from as u8, *to as u8]);
                    }
                    Step::Node { kind: Kernel::Point(point::Op::Exposure), .. } => { hash.update(b"exposure"); }
                    Step::Node { kind: Kernel::Spatial(spatial::Op::Blur), .. } => { hash.update(b"blur"); }
                    _ => return None,
                }
                let mut expensive = matches!(step, Step::Node { kind: Kernel::Spatial(spatial::Op::Blur), .. });
                for &dep in step.dependencies() {
                    let (key, previous_expensive) = keys[dep]?;
                    hash.update(key.as_bytes());
                    expensive |= previous_expensive;
                }
                Some((hash.finalize(), expensive))
            })() };
            keys.push(digest);
            if let Some((digest, true)) = digest && !roots.contains(&index) {
                candidate = Some(Self { index, file, digest });
            }
        }
        // If the graph ends at the expensive stage itself, it still benefits
        // from retaining the result when the graph is requested again unchanged.
        candidate.or_else(|| {
            let &[index] = roots else { return None; };
            let (digest, true) = keys[index]? else { return None; };
            Some(Self { index, file, digest })
        })
    }

    pub fn acquire(candidate: Option<Self>) -> Option<(usize, Data<'static>)> {
        LAST_STAGE.with_borrow_mut(|slot| {
            match (&*slot, candidate) {
                (Some((old, data)), Some(new)) if old.file == new.file && old.digest == new.digest => {
                    Some((new.index, data.clone()))
                }
                _ => { *slot = None; None }
            }
        })
    }

    pub fn store(self, data: &Data<'_>) {
        let Data::Owned(shape, pixels) = data else { return; };
        if !(65_536..=16_777_216).contains(&shape.len()) { return; }
        LAST_STAGE.with_borrow_mut(|slot| *slot = Some((self, Data::Owned(*shape, Arc::clone(pixels)))));
    }
}

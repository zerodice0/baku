//! Small FreeType adapter for Blender's sequencer text. FreeType decodes both
//! the shipped WOFF2 and user-provided font bytes; no subprocess or font search.
use anyhow::{Context, Result, ensure};
use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::LazyLock;

const DEFAULT: &[u8] = include_bytes!("vse_text/DejaVuSansMono.woff2");
type Ptr = *mut c_void;
#[repr(C)]
struct FaceHead {
    _header: [c_long; 5],
    _names: [Ptr; 2],
    _fixed: c_int,
    _sizes: Ptr,
    _num_charmaps: c_int,
    _charmaps: Ptr,
    _generic: [Ptr; 2],
    _bbox: [c_long; 4],
    _metrics: [u16; 8],
    glyph: *const GlyphSlot,
    size: *const SizeHead,
}
#[repr(C)]
struct SizeHead {
    _face: Ptr,
    _generic: [Ptr; 2],
    _ppem: [u16; 2],
    _scale: [c_long; 2],
    _ascender: c_long,
    descender: c_long,
    height: c_long,
    _max_advance: c_long,
}
#[repr(C)]
struct GlyphSlot {
    _pointers: [Ptr; 3],
    index: c_uint,
    _generic: [Ptr; 2],
    _metrics: [c_long; 8],
    _linear: [c_long; 2],
    adv: [c_long; 2],
    _format: c_uint,
    bitmap: Bitmap,
    left: c_int,
    top: c_int,
}
#[repr(C)]
struct Bitmap {
    rows: c_uint,
    width: c_uint,
    pitch: c_int,
    buffer: *const u8,
    grays: u16,
    mode: u8,
    _palette_mode: u8,
    _palette: Ptr,
}
struct Api {
    _lib: libloading::Library,
    init: unsafe extern "C" fn(*mut Ptr) -> c_int,
    done: unsafe extern "C" fn(Ptr) -> c_int,
    face: unsafe extern "C" fn(Ptr, *const u8, c_long, c_long, *mut *mut FaceHead) -> c_int,
    unface: unsafe extern "C" fn(*mut FaceHead) -> c_int,
    size: unsafe extern "C" fn(*mut FaceHead, c_long, c_long, c_uint, c_uint) -> c_int,
    load: unsafe extern "C" fn(*mut FaceHead, c_ulong, c_int) -> c_int,
    bold: unsafe extern "C" fn(*const GlyphSlot),
    italic: unsafe extern "C" fn(*const GlyphSlot),
    raster: unsafe extern "C" fn(*const GlyphSlot, c_int) -> c_int,
}
fn api() -> Result<&'static Api> {
    static FT: LazyLock<Result<Api, String>> = LazyLock::new(|| {
        // SAFETY: only the versioned FreeType ABI is loaded, and its dynamic
        // library outlives each function pointer and the face handles.
        unsafe {
            let lib = [
                "libfreetype.so.6",
                "libfreetype.6.dylib",
                "freetype.dll",
                "libfreetype-6.dll",
            ]
            .into_iter()
            .find_map(|f| libloading::Library::new(f).ok())
            .ok_or("FreeType library not found".to_owned())?;
            macro_rules! get {
                ($n:literal) => {
                    *lib.get(concat!($n, "\0").as_bytes())
                        .map_err(|e| e.to_string())?
                };
            }
            Ok(Api {
                init: get!("FT_Init_FreeType"),
                done: get!("FT_Done_FreeType"),
                face: get!("FT_New_Memory_Face"),
                unface: get!("FT_Done_Face"),
                size: get!("FT_Set_Char_Size"),
                load: get!("FT_Load_Char"),
                bold: get!("FT_GlyphSlot_Embolden"),
                italic: get!("FT_GlyphSlot_Oblique"),
                raster: get!("FT_Render_Glyph"),
                _lib: lib,
            })
        }
    });
    FT.as_ref().map_err(|e| anyhow::anyhow!("{e}"))
}
struct Instance<'a> {
    ft: &'a Api,
    library: Ptr,
    face: *mut FaceHead,
    _bytes: &'a [u8],
}
impl Drop for Instance<'_> {
    fn drop(&mut self) {
        // SAFETY: these handles were initialized by the same API and are never shared.
        unsafe {
            if !self.face.is_null() {
                (self.ft.unface)(self.face);
            }
            if !self.library.is_null() {
                (self.ft.done)(self.library);
            }
        }
    }
}

pub struct Glyph {
    pub left: i32,
    pub top: i32,
    pub width: usize,
    pub height: usize,
    pub advance: f32,
    pub coverage: Vec<u8>,
}
pub struct Font<'a> {
    inner: Instance<'a>,
    pub line_height: f32,
    pub descender: f32,
    bold: bool,
    italic: bool,
}
impl<'a> Font<'a> {
    pub fn new(font: Option<&'a [u8]>, px: f32, bold: bool, italic: bool) -> Result<Self> {
        let ft = api()?;
        let data = font.unwrap_or(DEFAULT);
        ensure!(
            data.len() <= 32 * 1024 * 1024,
            "font file exceeds size limit"
        );
        let mut inner = Instance {
            ft,
            library: null_mut(),
            face: null_mut(),
            _bytes: data,
        };
        let px = px.clamp(1.0, 2048.0);
        // SAFETY: FreeType owns its internal state; memory still outlives new_memory_face.
        let (height, descender) = unsafe {
            ensure!((ft.init)(&mut inner.library) == 0, "initializing FreeType");
            ensure!(
                (ft.face)(
                    inner.library,
                    data.as_ptr(),
                    data.len() as c_long,
                    0,
                    &mut inner.face
                ) == 0,
                "invalid sequencer font"
            );
            ensure!(
                !inner.face.is_null()
                    && (ft.size)(inner.face, 0, (px * 64.0).round() as c_long, 72, 72) == 0,
                "invalid font size"
            );
            let metrics = (*inner.face)
                .size
                .as_ref()
                .context("missing font size metrics")?;
            (
                (metrics.height as f32 / 64.0).max(1.0),
                metrics.descender as f32 / 64.0,
            )
        };
        Ok(Self {
            inner,
            line_height: height,
            descender,
            bold,
            italic,
        })
    }
    pub fn glyph(&mut self, c: char) -> Result<Glyph> {
        let ft = self.inner.ft;
        // SAFETY: the face is exclusively borrowed. Raster data lasts until
        // the next slot operation; copy only the verified rows before returning.
        unsafe {
            // Blender's default is light hinting with outline glyphs.
            const LIGHT_OUTLINE: c_int = (1 << 16) | (1 << 3);
            ensure!(
                (ft.load)(self.inner.face, c as c_ulong, LIGHT_OUTLINE) == 0,
                "cannot load glyph {c:?}"
            );
            let slot =
                NonNull::new((*self.inner.face).glyph.cast_mut()).context("missing glyph slot")?;
            if self.bold {
                (ft.bold)(slot.as_ptr());
            }
            if self.italic {
                (ft.italic)(slot.as_ptr());
            }
            ensure!(
                (ft.raster)(slot.as_ptr(), 0) == 0,
                "cannot render glyph {c:?}"
            );
            let slot = slot.as_ref();
            let b = &slot.bitmap;
            let (w, h) = (b.width as usize, b.rows as usize);
            let mut coverage = Vec::new();
            if w != 0 && h != 0 {
                ensure!(
                    w.saturating_mul(h) <= 4 * 1024 * 1024
                        && b.pitch > 0
                        && (b.pitch as usize) >= w
                        && b.mode == 2
                        && !b.buffer.is_null(),
                    "unsupported glyph bitmap"
                );
                coverage.reserve_exact(w * h);
                for row in 0..h {
                    coverage.extend_from_slice(std::slice::from_raw_parts(
                        b.buffer.add(row * b.pitch as usize),
                        w,
                    ));
                }
            }
            Ok(Glyph {
                left: slot.left,
                top: slot.top,
                width: w,
                height: h,
                advance: slot.adv[0] as f32 / 64.0,
                coverage,
            })
        }
    }
}

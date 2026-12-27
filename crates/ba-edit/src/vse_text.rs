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
    bbox: [c_long; 4],
    units_per_em: u16,
    _metrics: [u16; 7],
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
    linear: [c_long; 2],
    adv: [c_long; 2],
    format: c_uint,
    bitmap: Bitmap,
    left: c_int,
    top: c_int,
    outline: Outline,
}
#[repr(C)]
struct Outline {
    counts: [i16; 2],
    points: Ptr,
    tags: Ptr,
    contours: Ptr,
    flags: c_int,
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
    embolden: unsafe extern "C" fn(*mut Outline, c_long, c_long) -> c_int,
    translate: unsafe extern "C" fn(*const Outline, c_long, c_long),
    transform: unsafe extern "C" fn(*const Outline, *const [c_long; 4]),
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
                embolden: get!("FT_Outline_EmboldenXY"),
                translate: get!("FT_Outline_Translate"),
                transform: get!("FT_Outline_Transform"),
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

// Blender BLF's byte coverage curve. Keep the stored values: a one-byte
// change at 128 also changes which pixels seed the sequencer text outline.
const GLYPH_GAMMA: [u8; 256] = [
    0, 5, 9, 11, 14, 16, 19, 21, 23, 25, 26, 28, 30, 32, 34, 35, 37, 38, 40, 41,
    43, 44, 46, 47, 49, 50, 52, 53, 54, 56, 57, 58, 60, 61, 62, 64, 65, 66, 67, 69,
    70, 71, 72, 73, 75, 76, 77, 78, 79, 80, 82, 83, 84, 85, 86, 87, 88, 89, 91, 92,
    93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110,
    111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125, 126,
    127, 128, 129, 130, 131, 132, 133, 133, 134, 135, 136, 137, 138, 139, 140, 141,
    142, 143, 143, 144, 145, 146, 147, 148, 149, 150, 151, 151, 152, 153, 154, 155,
    156, 157, 157, 158, 159, 160, 161, 162, 163, 163, 164, 165, 166, 167, 168, 168,
    169, 170, 171, 172, 173, 173, 174, 175, 176, 177, 178, 178, 179, 180, 181, 182,
    182, 183, 184, 185, 186, 186, 187, 188, 189, 190, 190, 191, 192, 193, 194, 194,
    195, 196, 197, 198, 198, 199, 200, 201, 201, 202, 203, 204, 205, 205, 206, 207,
    208, 208, 209, 210, 211, 211, 212, 213, 214, 214, 215, 216, 217, 217, 218, 219,
    220, 220, 221, 222, 223, 223, 224, 225, 226, 226, 227, 228, 229, 229, 230, 231,
    231, 232, 233, 234, 234, 235, 236, 237, 237, 238, 239, 239, 240, 241, 242, 242,
    243, 244, 244, 245, 246, 247, 247, 248, 249, 249, 250, 251, 251, 252, 253, 254,
    254, 255,
];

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
    pub bounds_height: f32,
    builtin_mono: bool,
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
        let px = px.trunc().clamp(1.0, 2048.0);
        // SAFETY: FreeType owns its internal state; memory still outlives new_memory_face.
        let (height, descender, bounds_height) = unsafe {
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
            let face = &*inner.face;
            (
                (metrics.height as f32 / 64.0).max(1.0),
                metrics.descender as f32 / 64.0,
                if face.units_per_em != 0 {
                    (px * (face.bbox[3] - face.bbox[1]) as f32 / f32::from(face.units_per_em)).ceil()
                } else {
                    (metrics.height as f32 / 64.0).max(1.0)
                },
            )
        };
        Ok(Self {
            inner,
            line_height: height,
            descender,
            bounds_height,
            builtin_mono: font.is_none(),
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
            let mut slot =
                NonNull::new((*self.inner.face).glyph.cast_mut()).context("missing glyph slot")?;
            let glyph = slot.as_mut();
            if glyph.format == u32::from_be_bytes(*b"outl") {
                if self.bold {
                    let change = (self.line_height * 64. * (300. * 0.000225)) as c_long;
                    (ft.embolden)(&mut glyph.outline, change, 0);
                    if self.builtin_mono {
                        (ft.translate)(&glyph.outline, change / -2, 0);
                    } else if glyph.linear[0] != 0 {
                        glyph.adv[0] += change / 2;
                    }
                }
                if self.italic {
                    let skew = (8.0_f32 * 0.0225 * 65536.).round() as c_long;
                    (ft.transform)(&glyph.outline, &[65536, skew, 0, 65536]);
                }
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
                    coverage.extend(std::slice::from_raw_parts(
                        b.buffer.add(row * b.pitch as usize), w,
                    ).iter().map(|&v| GLYPH_GAMMA[v as usize]));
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

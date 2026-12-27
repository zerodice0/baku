use libc::{c_int, c_long, c_uint, c_ulong, c_void};
use std::{collections::HashMap, ptr, sync::LazyLock};

use super::pixels::{Data, Sampling, Shape, scalar};

// BLF's 1.43 gamma coverage table. Preserve its byte rounding before drawing.
const COVERAGE: [u8; 256] = [
    0, 5, 9, 11, 14, 16, 19, 21, 23, 25, 26, 28, 30, 32, 34, 35, 37, 38,
    40, 41, 43, 44, 46, 47, 49, 50, 52, 53, 54, 56, 57, 58, 60, 61, 62, 64,
    65, 66, 67, 69, 70, 71, 72, 73, 75, 76, 77, 78, 79, 80, 82, 83, 84, 85,
    86, 87, 88, 89, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104,
    105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122,
    123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 133, 134, 135, 136, 137, 138, 139,
    140, 141, 142, 143, 143, 144, 145, 146, 147, 148, 149, 150, 151, 151, 152, 153, 154, 155,
    156, 157, 157, 158, 159, 160, 161, 162, 163, 163, 164, 165, 166, 167, 168, 168, 169, 170,
    171, 172, 173, 173, 174, 175, 176, 177, 178, 178, 179, 180, 181, 182, 182, 183, 184, 185,
    186, 186, 187, 188, 189, 190, 190, 191, 192, 193, 194, 194, 195, 196, 197, 198, 198, 199,
    200, 201, 201, 202, 203, 204, 205, 205, 206, 207, 208, 208, 209, 210, 211, 211, 212, 213,
    214, 214, 215, 216, 217, 217, 218, 219, 220, 220, 221, 222, 223, 223, 224, 225, 226, 226,
    227, 228, 229, 229, 230, 231, 231, 232, 233, 234, 234, 235, 236, 237, 237, 238, 239, 239,
    240, 241, 242, 242, 243, 244, 244, 245, 246, 247, 247, 248, 249, 249, 250, 251, 251, 252,
    253, 254, 254, 255,
];
type Library = *mut c_void;
type Face = *mut FaceRec;
#[repr(C)]
struct FaceRec {
    flags_and_counts: [c_long; 5],
    names: [*const u8; 2],
    fixed_size_count: c_int,
    fixed_sizes: *const c_void,
    charmap_count: c_int,
    charmaps: *const c_void,
    generic: [*const c_void; 2],
    bbox: [c_long; 4],
    metrics: [i16; 8],
    glyph: *const GlyphSlot,
    size: *const SizeRec,
}
#[repr(C)]
struct SizeRec {
    face: Face,
    generic: [*const c_void; 2],
    ppem: [u16; 2],
    scale: [c_long; 2],
    ascender: c_long,
    descender: c_long,
    height: c_long,
}
#[repr(C)]
struct GlyphSlot {
    library: Library,
    face: Face,
    next: *const GlyphSlot,
    index: c_uint,
    generic: [*const c_void; 2],
    metrics: [c_long; 8],
    linear_advance: [c_long; 2],
    advance: [c_long; 2],
    format: c_uint,
    bitmap: Bitmap,
    left: c_int,
    top: c_int,
    outline: Outline,
    subglyph_count: c_uint,
    subglyphs: *const c_void,
    control_data: *const c_void,
    control_len: c_long,
    lsb_delta: c_long,
    rsb_delta: c_long,
}
#[repr(C)]
struct Outline {
    counts: [u16; 2],
    points: *const c_void,
    tags: *const u8,
    contours: *const u16,
    flags: c_int,
}
#[repr(C)]
struct VariationAxis {
    name: *const u8,
    range: [c_long; 3],
    tag: c_ulong,
    string_id: c_uint,
}
#[repr(C)]
struct Variations {
    axis_count: c_uint,
    design_count: c_uint,
    style_count: c_uint,
    axes: *const VariationAxis,
}
#[repr(C)]
struct Bitmap {
    rows: c_uint,
    width: c_uint,
    pitch: c_int,
    buffer: *const u8,
    grays: u16,
    mode: u8,
    palette_mode: u8,
    palette: *const c_void,
}

struct FreeType {
    _lib: libloading::Library,
    init: unsafe extern "C" fn(*mut Library) -> c_int,
    done: unsafe extern "C" fn(Library) -> c_int,
    new_face: unsafe extern "C" fn(Library, *const u8, c_long, c_long, *mut Face) -> c_int,
    done_face: unsafe extern "C" fn(Face) -> c_int,
    set_size: unsafe extern "C" fn(Face, c_long, c_long, c_uint, c_uint) -> c_int,
    glyph_index: unsafe extern "C" fn(Face, c_ulong) -> c_uint,
    load_glyph: unsafe extern "C" fn(Face, c_uint, c_int) -> c_int,
    render_glyph: unsafe extern "C" fn(*const GlyphSlot, c_int) -> c_int,
    get_kerning: unsafe extern "C" fn(Face, c_uint, c_uint, c_uint, *mut c_long) -> c_int,
    bounds: unsafe extern "C" fn(*const Outline, *mut c_long),
    var_axes: unsafe extern "C" fn(Face, *mut *mut Variations) -> c_int,
    done_variations: unsafe extern "C" fn(Library, *mut Variations) -> c_int,
    set_variations: unsafe extern "C" fn(Face, c_uint, *const c_long) -> c_int,
    mul_fix: unsafe extern "C" fn(c_long, c_long) -> c_long,
    mul_div: unsafe extern "C" fn(c_long, c_long, c_long) -> c_long,
}

impl FreeType {
    fn get() -> Option<&'static Self> {
        static FT: LazyLock<Option<FreeType>> = LazyLock::new(|| {
            let names = if cfg!(target_os = "windows") { &["freetype.dll", "libfreetype-6.dll"][..] }
                else if cfg!(target_os = "macos") { &["libfreetype.6.dylib", "/opt/homebrew/lib/libfreetype.6.dylib"][..] }
                else { &["libfreetype.so.6"][..] };
            // All symbol signatures match the public FreeType C ABI. Keep the library loaded.
            let lib = names.iter().find_map(|name| unsafe { libloading::Library::new(name).ok() })?;
            macro_rules! load { ($name:literal) => { *unsafe { lib.get(concat!($name, "\0").as_bytes()) }.ok()? }; }
            Some(FreeType {
                init: load!("FT_Init_FreeType"), done: load!("FT_Done_FreeType"),
                new_face: load!("FT_New_Memory_Face"), done_face: load!("FT_Done_Face"),
                set_size: load!("FT_Set_Char_Size"), glyph_index: load!("FT_Get_Char_Index"),
                load_glyph: load!("FT_Load_Glyph"), render_glyph: load!("FT_Render_Glyph"),
                get_kerning: load!("FT_Get_Kerning"), bounds: load!("FT_Outline_Get_CBox"),
                var_axes: load!("FT_Get_MM_Var"), done_variations: load!("FT_Done_MM_Var"),
                set_variations: load!("FT_Set_Var_Design_Coordinates"),
                mul_fix: load!("FT_MulFix"), mul_div: load!("FT_MulDiv"), _lib: lib,
            })
        });
        FT.as_ref()
    }
}

struct Font<'a> {
    ft: &'static FreeType,
    library: Library,
    face: Face,
    _bytes: &'a [u8],
}

impl Drop for Font<'_> {
    fn drop(&mut self) {
        // The face owns pointers into the library and borrowed bytes.
        unsafe {
            if !self.face.is_null() { (self.ft.done_face)(self.face); }
            (self.ft.done)(self.library);
        }
    }
}

impl<'a> Font<'a> {
    fn open(bytes: &'a [u8], size: f32) -> Option<Self> {
        let ft = FreeType::get()?;
        let mut library = ptr::null_mut();
        unsafe {
            if (ft.init)(&mut library) != 0 { return None; }
            let mut font = Self { ft, library, face: ptr::null_mut(), _bytes: bytes };
            let length = c_long::try_from(bytes.len()).ok()?;
            if (ft.new_face)(library, bytes.as_ptr(), length, 0, &mut font.face) != 0
                || (ft.set_size)(font.face, 0, (size * 64.).round() as c_long, 72, 72) != 0
            { return None; }
            font.variations(size);
            Some(font)
        }
    }

    fn variations(&self, size: f32) {
        let mut axes = ptr::null_mut();
        unsafe {
            if (self.ft.var_axes)(self.face, &mut axes) != 0 { return; }
            let axis_count = (*axes).axis_count;
            if axis_count > 0 {
                let options = std::slice::from_raw_parts((*axes).axes, axis_count as usize);
                let fix = |v: f32| (v * 65536.).round() as c_long;
                let coords: Vec<_> = options.iter().map(|axis| {
                    let [lo, default, hi] = axis.range;
                    match axis.tag as u32 {
                        tag if tag == u32::from_be_bytes(*b"wght") => fix(400.).clamp(lo, hi),
                        tag if tag == u32::from_be_bytes(*b"opsz") => fix(size).clamp(lo, hi),
                        _ => default,
                    }
                }).collect();
                (self.ft.set_variations)(self.face, axis_count, coords.as_ptr());
            }
            (self.ft.done_variations)(self.library, axes);
        }
    }

    fn glyph(&self, ch: char) -> Option<Glyph> {
        // The active glyph slot is valid until the next load on this face.
        unsafe {
            let index = (self.ft.glyph_index)(self.face, c_ulong::from(ch as u32));
            if (self.ft.load_glyph)(self.face, index, (1 << 3) | (1 << 16) | (1 << 20)) != 0 { return None; }
            let slot = (*self.face).glyph;
            if (self.ft.render_glyph)(slot, 0) != 0 { return None; }
            let slot = &*slot;
            let bitmap = &slot.bitmap;
            let w = bitmap.width as usize;
            let h = bitmap.rows as usize;
            let mut pixels = vec![0; w.checked_mul(h)?];
            if w > 0 && h > 0 && !bitmap.buffer.is_null() {
                let gray_scale = 255 / u8::try_from(bitmap.grays.saturating_sub(1)).unwrap_or(255).max(1);
                for y in 0..h {
                    let row = bitmap.buffer.offset(y as isize * bitmap.pitch as isize);
                    for x in 0..w {
                        pixels[y * w + x] = match bitmap.mode {
                            1 => if *row.add(x / 8) & (128 >> (x % 8)) != 0 { 255 } else { 0 },
                            2 => COVERAGE[usize::from((*row.add(x)).saturating_mul(gray_scale))],
                            7 => *row.add(x * 4 + 3),
                            _ => 0,
                        };
                    }
                }
            }
            let mut bbox = [0; 4];
            (self.ft.bounds)(&slot.outline, bbox.as_mut_ptr());
            Some(Glyph {
                index, left: slot.left, top: slot.top, width: w, advance: slot.advance[0],
                lsb: slot.lsb_delta, rsb: slot.rsb_delta, bbox: [bbox[0], bbox[2]], pixels,
            })
        }
    }

    fn metrics(&self) -> (i32, i32) {
        let metrics = unsafe { &*(*self.face).size };
        ((metrics.height as i32 / 64).max(1), metrics.descender as i32 / 64)
    }

    fn step(&self, pen: c_long, previous: Option<&Glyph>, glyph: &Glyph) -> c_long {
        let kern = previous.map_or(0, |previous| {
            let mut result = [0; 2];
            unsafe {
                (self.ft.get_kerning)(self.face, previous.index, glyph.index, 2, result.as_mut_ptr());
                let size = &*(*self.face).size;
                let scaled = (self.ft.mul_fix)(result[0], size.scale[0]);
                let ppem = c_long::from(size.ppem[0]);
                if ppem < 25 { (self.ft.mul_div)(scaled, ppem, 25) } else { scaled }
            }
        });
        (pen + kern + glyph.lsb - previous.map_or(0, |g| g.rsb) + 32) & !63
    }
}

struct Glyph {
    index: c_uint,
    left: i32,
    top: i32,
    width: usize,
    advance: c_long,
    lsb: c_long,
    rsb: c_long,
    bbox: [c_long; 2],
    pixels: Vec<u8>,
}

struct Line {
    glyphs: Vec<(char, i32)>,
    left: i32,
    width: i32,
}

fn line(font: &Font<'_>, glyphs: &HashMap<char, Glyph>, text: &str) -> Line {
    let mut pen = 0;
    let mut last = None;
    let (mut left, mut right) = (c_long::MAX, c_long::MIN);
    let glyphs: Vec<_> = text.chars().filter_map(|c| {
        let glyph = glyphs.get(&c)?;
        let x = font.step(pen, last, glyph);
        pen = x + glyph.advance;
        left = left.min(x + glyph.bbox[0].min(0));
        right = right.max(pen.max(x + glyph.bbox[1]));
        last = Some(glyph);
        Some((c, (x >> 6) as i32))
    }).collect();
    let (left, right) = if glyphs.is_empty() { (0, 0) } else { ((left >> 6) as i32, ((right + 63) >> 6) as i32) };
    Line { glyphs, left, width: right - left }
}

fn breaking_space(ch: char) -> bool {
    matches!(ch, ' ' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{205F}' | '\u{3000}')
}

fn breaks_after(ch: char, before: char) -> bool {
    match ch {
        '\\' | '_' | '\u{2E80}'..='\u{2FFF}' | '\u{3040}'..='\u{309F}' | '\u{30A2}'..='\u{30FA}'
        | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{3130}'..='\u{318F}'
        | '\u{0F0D}' | '\u{0F0B}' => true,
        '/' => !before.is_ascii_digit(),
        '-' | '\u{2010}' | '\u{2014}' => !breaking_space(before),
        _ => false,
    }
}

fn breaks_before(ch: char, before: char) -> bool {
    if breaking_space(ch) { return false; }
    match before {
        ',' | ':' | ';' | '\u{037E}' | '\u{0589}' | '\u{060C}' | '\u{060D}' | '\u{07F8}' | '\u{2044}' =>
            !ch.is_ascii_digit(),
        '.' => ch != '.' && !ch.is_ascii_digit(),
        '\u{3001}' | '\u{3002}' | '\u{FE10}'..='\u{FE12}' | '\u{FE50}' | '\u{FE52}' | '\u{FF0C}'
        | '\u{FF0E}' | '\u{FF61}' | '\u{FF64}' | '!' | '?' | '\u{05C6}' | '\u{061B}' | '\u{061E}'
        | '\u{061F}' | '\u{06D4}' | '\u{07F9}' | '\u{0F0D}' | '\u{FF01}' | '\u{FF1F}' => true,
        _ => false,
    }
}

pub(super) fn render(
    text: &str, custom_font: Option<&[u8]>, size: f32, horizontal: i32, vertical: i32, wrap: Option<i32>,
) -> Result<Data<'static>, String> {
    let empty = || Ok(Data::Constant([0.; 4]));
    if text.is_empty() || size <= 0. || !size.is_finite() { return empty(); }
    if FreeType::get().is_none() { return Err("FreeType shared library is unavailable".into()); }
    let Some(font) = Font::open(custom_font.unwrap_or(include_bytes!("font/Inter.woff2")), size) else {
        return empty();
    };
    let text = text.split('\0').next().unwrap_or_default();
    let mut glyphs = HashMap::new();
    for ch in text.chars().filter(|ch| !ch.is_control()) {
        if let std::collections::hash_map::Entry::Vacant(entry) = glyphs.entry(ch)
            && let Some(glyph) = font.glyph(ch)
        { entry.insert(glyph); }
    }
    let mut lines = Vec::new();
    for text in text.split_terminator('\n') {
        let Some(limit) = wrap else { lines.push(line(&font, &glyphs, text)); continue; };
        let mut start = 0;
        let mut cursor = 0;
        let mut last_break = (0, 0);
        let mut pen = 0;
        let mut prev = None;
        while cursor < text.len() {
            let ch = text[cursor..].chars().next().unwrap();
            let next = cursor + ch.len_utf8();
            let Some(glyph) = glyphs.get(&ch) else { cursor = next; continue; };
            let x = font.step(pen, prev.and_then(|(c, _)| glyphs.get(&c)), glyph);
            pen = x + glyph.advance;
            if pen >= c_long::from(limit).saturating_mul(64) && x != 0 && last_break.1 > start {
                lines.push(line(&font, &glyphs, &text[start..last_break.0]));
                (start, cursor, pen, prev) = (last_break.1, last_break.1, 0, None);
                continue;
            }
            if let Some((before, previous_index)) = prev {
                if !breaking_space(ch) && breaking_space(before) {
                    last_break = (previous_index, cursor);
                } else if breaks_after(ch, before) {
                    last_break = (next, next);
                } else if breaks_before(ch, before) {
                    last_break = (cursor, cursor);
                }
            }
            prev = Some((ch, cursor));
            cursor = next;
        }
        lines.push(line(&font, &glyphs, &text[start..]));
    }
    let width = lines.iter().map(|line| line.width).max().unwrap_or(0);
    let left = lines.iter().map(|line| line.left).min().unwrap_or(0);
    if width == 0 { return empty(); }
    let (line_height, descender) = font.metrics();
    let height = (line_height as u32).checked_mul(lines.len().try_into().map_err(|_| "text has too many lines")?)
        .ok_or("text image height overflow")?;
    let shape = Shape::new(width as u32, height).map_err(|err| err.to_string())?;
    let mut data = vec![scalar(0.); shape.len()];
    for (row, line) in lines.iter().enumerate() {
        let align = match horizontal { 0 => 0, 2 => width - line.width, _ => (width - line.width) / 2 };
        let baseline = ((row + 1) * line_height as usize) as i32 + descender;
        for &(ch, pen) in &line.glyphs {
            let g = &glyphs[&ch];
            if g.width == 0 { continue; }
            let x0 = pen + align + g.left - left;
            let y0 = baseline - g.top;
            for (y, coverage) in g.pixels.chunks_exact(g.width).enumerate() {
                let yy = y0 + y as i32;
                if yy < 0 || yy >= height as i32 { continue; }
                for (x, alpha) in coverage.iter().enumerate() {
                    let xx = x0 + x as i32;
                    if xx >= 0 && xx < width && *alpha != 0 {
                        let dst = &mut data[yy as usize * shape.w + xx as usize][0];
                        *dst = f32::from(*alpha) / 255.;
                    }
                }
            }
        }
    }
    let offset_x = left as f32 + match horizontal { 0 => width as f32 * 0.5, 2 => -(width as f32) * 0.5, _ => 0. };
    let offset_y = match vertical {
        0 => -(height as f32) * 0.5,
        1 => -(height as f32) * 0.5 + (line_height + descender) as f32,
        3 => height as f32 * 0.5 + descender as f32,
        4 => height as f32 * 0.5,
        _ => 0.,
    };
    Ok(Data::owned(shape, data).transformed(shape, Sampling {
        interpolation: 1, extension: [0; 2], gpu_filter: None,
        forward: [[1., 0., offset_x], [0., 1., offset_y]],
        inverse: [[1., 0., -offset_x], [0., 1., -offset_y]],
    }))
}

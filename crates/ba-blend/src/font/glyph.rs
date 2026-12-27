//! Glyphs as Blender's font curves: the raw FreeType outline points (font
//! units, variation instance Blender selects) converted to Bézier contours like
//! `blf_glyph_to_curves`, with Blender's vfont metrics.

use super::{builtin, fallback};
use crate::curves::BezData;
use rustc_hash::FxHashMap;
use skrifa::instance::{Location, LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlineGlyphFormat, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::raw::tables::glyf::{Anchor, Glyph as RawGlyph};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use std::sync::{Arc, Mutex, OnceLock};

const HD_FREE: i64 = 0;
const HD_VECT: i64 = 2;
const HD_ALIGN: i64 = 3;

/// A character of a vector font: advance, outline bounds and contours, all in
/// units of the font size.
pub(super) struct VChar {
    pub width: f32,
    /// `[xmin, xmax, ymin, ymax]`.
    pub bounds: [f32; 4],
    pub contours: Vec<Vec<BezData>>,
}

#[derive(Clone, Copy)]
pub(super) struct Metrics {
    pub ascend_ratio: f32,
    pub em_ratio: f32,
}

impl Metrics {
    pub fn ascent(self) -> f32 {
        self.ascend_ratio * self.em_ratio
    }
    pub fn descent(self) -> f32 {
        self.em_ratio - self.ascent()
    }
}

enum Outlines {
    Builtin,
    Missing,
    Sfnt { data: Arc<[u8]>, location: Location, scale: f32 },
}

pub(super) struct Face {
    pub metrics: Metrics,
    /// Distinguishes faces in glyph caches.
    pub id: u64,
    outlines: Outlines,
    chars: Mutex<FxHashMap<char, Option<Arc<VChar>>>>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PointTag {
    On,
    Conic,
    Cubic,
}

pub(super) type RawPoint = ([f32; 2], PointTag);

fn open(data: &[u8]) -> Option<FontRef<'_>> {
    if data.starts_with(b"ttcf") {
        FontRef::from_index(data, 0).ok()
    } else {
        FontRef::new(data).ok()
    }
}

impl Face {
    pub fn builtin() -> Arc<Self> {
        static BUILTIN: OnceLock<Arc<Face>> = OnceLock::new();
        BUILTIN
            .get_or_init(|| {
                Arc::new(Self {
                    metrics: Metrics { ascend_ratio: builtin::ASCENT, em_ratio: builtin::EM },
                    id: 0,
                    outlines: Outlines::Builtin,
                    chars: Mutex::default(),
                })
            })
            .clone()
    }

    /// A font whose file cannot be read: every character is a placeholder.
    pub fn missing() -> Arc<Self> {
        static MISSING: OnceLock<Arc<Face>> = OnceLock::new();
        MISSING
            .get_or_init(|| {
                Arc::new(Self {
                    metrics: Metrics { ascend_ratio: 0.8, em_ratio: 1.0 },
                    id: u64::MAX,
                    outlines: Outlines::Missing,
                    chars: Mutex::default(),
                })
            })
            .clone()
    }

    pub fn new(data: Arc<[u8]>, id: u64) -> Option<Self> {
        let font = open(&data)?;
        font.outline_glyphs().format()?;
        let head = font.head().ok()?;
        let (y_min, y_max) = (i32::from(head.y_min()), i32::from(head.y_max()));
        let os2 = font.os2().ok();
        let (mut ascender, mut descender) = font
            .hhea()
            .ok()
            .map_or((0, 0), |h| (i32::from(h.ascender().to_i16()), i32::from(h.descender().to_i16())));
        if ascender == 0 && descender == 0 && let Some(os2) = &os2 {
            ascender = i32::from(os2.s_typo_ascender());
            descender = i32::from(os2.s_typo_descender());
            if ascender == 0 && descender == 0 {
                ascender = i32::from(os2.us_win_ascent());
                descender = -i32::from(os2.us_win_descent());
            }
        }
        let complete = ascender != 0 && descender != 0 && ascender != descender;
        let mut metrics = Metrics { ascend_ratio: 0.8, em_ratio: 1.0 };
        if complete {
            metrics.ascend_ratio = ascender as f32 / (ascender - descender) as f32;
        }
        let scale = if y_max != y_min {
            if complete {
                metrics.em_ratio = (ascender - descender) as f32 / (y_max - y_min) as f32;
            }
            (1.0 / f64::from(y_max - y_min)) as f32
        } else {
            (1.0 / 1000.0) as f32
        };
        let location = variation(&font);
        Some(Self { metrics, id, outlines: Outlines::Sfnt { data, location, scale }, chars: Mutex::default() })
    }

    /// The character's curves, or `None` when the font has no glyph for it.
    pub fn vchar(&self, ch: char) -> Option<Arc<VChar>> {
        let cached = self.chars.lock().unwrap_or_else(|e| e.into_inner()).get(&ch).cloned();
        if let Some(found) = cached {
            return found;
        }
        let made = self.load(ch).map(Arc::new);
        self.chars.lock().unwrap_or_else(|e| e.into_inner()).insert(ch, made.clone());
        made
    }

    fn load(&self, ch: char) -> Option<VChar> {
        let ch = match ch {
            '\u{10}' | '\u{13}' => return None,
            c if (c as u32) < 32 => ' ',
            c => c,
        };
        match &self.outlines {
            Outlines::Builtin => builtin_char(ch),
            Outlines::Missing => None,
            Outlines::Sfnt { data, location, scale } => {
                let font = open(data)?;
                let gid = font.charmap().map(ch).filter(|g| g.to_u32() != 0)?;
                let (contours, advance) = outline(&font, gid, location)?;
                Some(vchar(&contours, advance, control_box(&contours), *scale))
            }
        }
    }
}

/// Weight, width, slant and optical size Blender sets on variable fonts.
fn variation(font: &FontRef<'_>) -> Location {
    let os2 = font.os2().ok();
    let mac_style = font.head().ok().map_or(0, |h| h.mac_style().bits());
    let mut weight = os2.as_ref().map_or(400, |t| t.us_weight_class());
    if !(1..=1000).contains(&weight) {
        weight = 400;
    }
    if weight == 400 && mac_style & 1 != 0 {
        weight = 700;
    }
    let width = match os2.as_ref().map_or(5, |t| t.us_width_class()) {
        1 => 0.5,
        2 => 0.625,
        3 => 0.75,
        4 => 0.875,
        6 => 1.125,
        7 => 1.25,
        8 => 1.5,
        9 => 2.0,
        _ => 1.0,
    };
    let mut slant = font
        .post()
        .ok()
        .map_or(0.0, |p| p.italic_angle().to_f64() as f32)
        * -1.0;
    if slant == 0.0 && mac_style & 2 != 0 {
        slant = 8.0;
    }
    font.axes().location([
        (Tag::new(b"wght"), f32::from(weight)),
        (Tag::new(b"wdth"), width * 100.0),
        (Tag::new(b"slnt"), -slant),
        (Tag::new(b"opsz"), 16.0),
    ])
}

/// Contours in font units with FreeType point tags, and the advance.
fn outline(font: &FontRef<'_>, gid: GlyphId, location: &Location) -> Option<(Vec<Vec<RawPoint>>, f32)> {
    let location_ref = LocationRef::from(location);
    let advance = font.glyph_metrics(Size::unscaled(), location_ref).advance_width(gid)?;
    let outlines = font.outline_glyphs();
    let is_glyf = outlines.format() == Some(OutlineGlyphFormat::Glyf);
    let default_instance = location.coords().iter().all(|c| c.to_bits() == 0);
    let raw = if is_glyf { raw_glyf(font, gid) } else { None };
    if default_instance && let Some(raw) = raw {
        return Some((raw, advance));
    }
    let mut pen = Pen::default();
    outlines.get(gid)?.draw(DrawSettings::unhinted(Size::unscaled(), location_ref), &mut pen).ok()?;
    pen.finish();
    let contours = match raw_glyf(font, gid).filter(|_| is_glyf) {
        Some(raw) => raw
            .iter()
            .zip(&pen.contours)
            .map(|(flags, drawn)| place(flags, drawn))
            .collect(),
        None => pen.contours.iter().map(PenContour::cubic_points).collect(),
    };
    Some((contours, advance))
}

/// Raw `glyf` points of the default instance, components applied as FreeType
/// does when loading unscaled outlines.
fn raw_glyf(font: &FontRef<'_>, gid: GlyphId) -> Option<Vec<Vec<RawPoint>>> {
    let loca = font.loca(None).ok()?;
    let glyf = font.glyf().ok()?;
    let mut contours = Vec::new();
    append_glyph(&loca, &glyf, gid, 0, &mut contours)?;
    // FreeType shifts the outline so the left side bearing matches `hmtx`.
    if let Some(glyph) = loca.get_glyf(gid, &glyf).ok()? {
        let x_min = i32::from(match &glyph {
            RawGlyph::Simple(g) => g.x_min(),
            RawGlyph::Composite(g) => g.x_min(),
        });
        let lsb = font.hmtx().ok()?.side_bearing(gid).map_or(x_min, i32::from);
        let shift = (lsb - x_min) as f32;
        if shift != 0.0 {
            for p in contours.iter_mut().flatten() {
                p.0[0] += shift;
            }
        }
    }
    Some(contours)
}

fn append_glyph(
    loca: &skrifa::raw::tables::loca::Loca<'_>,
    glyf: &skrifa::raw::tables::glyf::Glyf<'_>,
    gid: GlyphId,
    depth: u8,
    out: &mut Vec<Vec<RawPoint>>,
) -> Option<()> {
    let Some(glyph) = loca.get_glyf(gid, glyf).ok()? else {
        return Some(());
    };
    match glyph {
        RawGlyph::Simple(simple) => {
            let points: Vec<_> = simple.points().collect();
            let mut start = 0;
            for end in simple.end_pts_of_contours() {
                let end = usize::from(end.get()) + 1;
                let contour = points.get(start..end)?;
                out.push(
                    contour
                        .iter()
                        .map(|p| {
                            let tag = if p.on_curve { PointTag::On } else { PointTag::Conic };
                            ([f32::from(p.x), f32::from(p.y)], tag)
                        })
                        .collect(),
                );
                start = end;
            }
        }
        RawGlyph::Composite(composite) => {
            if depth >= 32 {
                return None;
            }
            let first = out.len();
            for component in composite.components() {
                let begin = out.len();
                append_glyph(loca, glyf, component.glyph.into(), depth + 1, out)?;
                let t = component.transform;
                let fixed = |v: skrifa::raw::types::F2Dot14| i64::from(v.to_bits()) << 2;
                let (xx, xy, yx, yy) = (fixed(t.xx), fixed(t.xy), fixed(t.yx), fixed(t.yy));
                let identity = (xx, xy, yx, yy) == (0x10000, 0, 0, 0x10000);
                let mul = |a: i64, b: i64| {
                    let p = a * b;
                    (p + 0x8000 - i64::from(p < 0)) >> 16
                };
                let apply = |p: [f32; 2]| {
                    let (x, y) = (p[0] as i64, p[1] as i64);
                    [(mul(x, xx) + mul(y, xy)) as f32, (mul(x, yx) + mul(y, yy)) as f32]
                };
                if !identity {
                    for p in out[begin..].iter_mut().flatten() {
                        p.0 = apply(p.0);
                    }
                }
                let offset = match component.anchor {
                    Anchor::Offset { x, y } => {
                        let offset = [f32::from(x), f32::from(y)];
                        if !identity && component.flags.contains(skrifa::raw::tables::glyf::CompositeGlyphFlags::SCALED_COMPONENT_OFFSET) {
                            apply(offset)
                        } else {
                            offset
                        }
                    }
                    Anchor::Point { base, component: point } => {
                        let target = out[first..begin].iter().flatten().nth(usize::from(base))?.0;
                        let moved = out[begin..].iter().flatten().nth(usize::from(point))?.0;
                        [target[0] - moved[0], target[1] - moved[1]]
                    }
                };
                for p in out[begin..].iter_mut().flatten() {
                    p.0 = [p.0[0] + offset[0], p.0[1] + offset[1]];
                }
            }
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
enum Segment {
    Line([f32; 2]),
    Quad([f32; 2], [f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2]),
}

struct PenContour {
    start: [f32; 2],
    segments: Vec<Segment>,
}

impl PenContour {
    /// CFF points in FreeType's order: the closing point is not repeated.
    fn cubic_points(&self) -> Vec<RawPoint> {
        let mut points = vec![(self.start, PointTag::On)];
        for &segment in &self.segments {
            match segment {
                Segment::Line(p) => points.push((p, PointTag::On)),
                Segment::Quad(c, p) => points.extend([(c, PointTag::Conic), (p, PointTag::On)]),
                Segment::Cubic(a, b, p) => {
                    points.extend([(a, PointTag::Cubic), (b, PointTag::Cubic), (p, PointTag::On)])
                }
            }
        }
        if points.len() > 1 && points.last() == Some(&(self.start, PointTag::On)) {
            points.pop();
        }
        points
    }
}

/// Positions of a variation instance placed back on the raw point order, using
/// FreeType's choice of start point.
fn place(flags: &[RawPoint], drawn: &PenContour) -> Vec<RawPoint> {
    let n = flags.len();
    let mut out = flags.to_vec();
    if n == 0 {
        return out;
    }
    let on = |i: usize| flags[i].1 == PointTag::On;
    let order: Vec<usize> = if on(0) {
        out[0].0 = drawn.start;
        (1..n).collect()
    } else if on(n - 1) {
        out[n - 1].0 = drawn.start;
        (0..n - 1).collect()
    } else {
        (0..n).collect()
    };
    let mut k = 0;
    for &segment in &drawn.segments {
        match segment {
            Segment::Line(p) | Segment::Cubic(_, _, p) => {
                if let Some(&i) = order.get(k) {
                    out[i].0 = p;
                    k += 1;
                }
            }
            Segment::Quad(c, p) => {
                if let Some(&i) = order.get(k) {
                    out[i].0 = c;
                    k += 1;
                }
                if let Some(&i) = order.get(k)
                    && on(i)
                {
                    out[i].0 = p;
                    k += 1;
                }
            }
        }
    }
    out
}

#[derive(Default)]
struct Pen {
    contours: Vec<PenContour>,
    open: Option<PenContour>,
}

impl Pen {
    fn push(&mut self, segment: Segment) {
        if let Some(c) = &mut self.open {
            c.segments.push(segment);
        }
    }
    fn finish(&mut self) {
        if let Some(c) = self.open.take() {
            self.contours.push(c);
        }
    }
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish();
        self.open = Some(PenContour { start: [x, y], segments: Vec::new() });
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push(Segment::Line([x, y]));
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.push(Segment::Quad([cx0, cy0], [x, y]));
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.push(Segment::Cubic([cx0, cy0], [cx1, cy1], [x, y]));
    }
    fn close(&mut self) {
        self.finish();
    }
}

/// `blf_glyph_to_curves` for one contour.
pub(super) fn to_bezier(points: &[RawPoint], scale: f32) -> Vec<BezData> {
    let n = points.len();
    let mut out = Vec::new();
    let len2 = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1]);
    let bezier = |left: [f32; 2], co: [f32; 2], right: [f32; 2], h1, h2| BezData {
        vec: [[left[0], left[1], 0.0], [co[0], co[1], 0.0], [right[0], right[1], 0.0]],
        tilt: 0.0,
        radius: 1.0,
        h1,
        h2,
    };
    for k in 0..n {
        let (p, tag) = points[k];
        let (next, next_tag) = points[(k + 1) % n];
        // Virtual on-curve point between two conic points.
        if tag == PointTag::Conic && next_tag == PointTag::Conic {
            let mid: [f32; 2] = std::array::from_fn(|a| (p[a] + next[a]) * scale / 2.0);
            let left = std::array::from_fn(|a| (mid[a] + (2.0 * p[a]) * scale) / 3.0);
            let right = std::array::from_fn(|a| (mid[a] + (2.0 * next[a]) * scale) / 3.0);
            out.push(bezier(left, mid, right, HD_ALIGN, HD_ALIGN));
        }
        if tag != PointTag::On {
            continue;
        }
        let (prev, prev_tag) = points[(k + n - 1) % n];
        let handle = |other: [f32; 2], other_tag: PointTag| -> ([f32; 2], i64) {
            match other_tag {
                PointTag::Cubic => (std::array::from_fn(|a| other[a] * scale), HD_FREE),
                PointTag::Conic => (
                    std::array::from_fn(|a| (p[a] + 2.0 * other[a]) * scale / 3.0),
                    HD_FREE,
                ),
                PointTag::On => (
                    std::array::from_fn(|a| p[a] * scale - (p[a] - other[a]) * scale / 3.0),
                    HD_VECT,
                ),
            }
        };
        let (left, mut h1) = handle(prev, prev_tag);
        let co: [f32; 2] = std::array::from_fn(|a| p[a] * scale);
        let (right, mut h2) = handle(next, next_tag);
        if h1 != HD_VECT && h2 != HD_VECT {
            // Aligned handles: collinear and on opposite sides of the point.
            let u = [right[0] - co[0], right[1] - co[1]];
            let h = [left[0] - co[0], left[1] - co[1]];
            let dot = u[0] * u[0] + u[1] * u[1];
            let lambda = if dot > 0.0 { (h[0] * u[0] + h[1] * u[1]) / dot } else { 0.0 };
            let closest = [co[0] + u[0] * lambda, co[1] + u[1] * lambda];
            let eps2 = 0.0001f32 * 0.0001;
            if len2(closest, left) < 0.001 * 0.001
                && len2(left, co) > eps2
                && len2(co, right) > eps2
                && len2(left, right) > eps2
                && len2(left, right) > len2(left, co).max(len2(co, right))
            {
                (h1, h2) = (HD_ALIGN, HD_ALIGN);
            }
        }
        out.push(bezier(left, co, right, h1, h2));
    }
    out
}

fn builtin_char(ch: char) -> Option<VChar> {
    match builtin::raw(ch as u32) {
        Some(raw) => Some(vchar(&raw.contours, f32::from(raw.advance), control_box(&raw.contours), builtin::SCALE)),
        None => fallback_char(ch),
    }
}

/// A fallback font's glyph, scaled to the built-in font's em like
/// `blf_glyph_ensure_outline`.
fn fallback_char(ch: char) -> Option<VChar> {
    let data = fallback::font_with(ch)?;
    let font = open(&data)?;
    let gid = font.charmap().map(ch)?;
    let upem = i64::from(font.head().ok()?.units_per_em());
    // The built-in font's weight 400, width 100% and size 16.
    let location = font.axes().location([
        (Tag::new(b"wght"), 400.0),
        (Tag::new(b"wdth"), 100.0),
        (Tag::new(b"slnt"), 0.0),
        (Tag::new(b"opsz"), 16.0),
    ]);
    let (mut contours, advance) = outline(&font, gid, &location)?;
    let [xmin, xmax, ymin, ymax] = control_box(&contours);
    let ratio = builtin::UNITS_PER_EM as f64 / upem as f64;
    let fixed = (ratio * 65536.0).round() as i64;
    let mul = |a: i64, b: i64| {
        let p = a * b;
        (p + 0x8000 - i64::from(p < 0)) >> 16
    };
    for p in contours.iter_mut().flatten() {
        p.0 = p.0.map(|v| mul(v as i64, fixed) as f32);
    }
    let advance = (f64::from(advance) * ratio) as i64;
    // Metrics are rescaled with `FT_MulDiv`, rounding half away from zero.
    let scale_metric = |v: f32| {
        let p = v as i64 * builtin::UNITS_PER_EM;
        let q = (p.abs() + upem / 2) / upem;
        (if p < 0 { -q } else { q }) as f32
    };
    let (left, width) = (scale_metric(xmin), scale_metric(xmax - xmin));
    let (top, height) = (scale_metric(ymax), scale_metric(ymax - ymin));
    Some(vchar(&contours, advance as f32, [left, left + width, top - height, top], builtin::SCALE))
}

fn control_box(contours: &[Vec<RawPoint>]) -> [f32; 4] {
    let mut bounds: Option<[f32; 4]> = None;
    for ([x, y], _) in contours.iter().flatten() {
        let b = bounds.get_or_insert([*x, *x, *y, *y]);
        b[0] = b[0].min(*x);
        b[1] = b[1].max(*x);
        b[2] = b[2].min(*y);
        b[3] = b[3].max(*y);
    }
    bounds.unwrap_or_default()
}

fn vchar(contours: &[Vec<RawPoint>], advance: f32, bounds: [f32; 4], scale: f32) -> VChar {
    VChar {
        width: advance * scale,
        bounds: bounds.map(|v| v * scale),
        contours: contours.iter().map(|c| to_bezier(c, scale)).collect(),
    }
}

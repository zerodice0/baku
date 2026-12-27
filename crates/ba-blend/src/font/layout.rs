//! Text layout following Blender's `vfont_to_curve`: wrapping, text boxes,
//! alignment, scale-to-fit and text on a curve, in font-size units.

use super::glyph::{Face, Metrics, VChar};
use crate::Value;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};
use unicode_width::UnicodeWidthChar;

pub(super) const BOLD: i64 = 1 << 0;
pub(super) const ITALIC: i64 = 1 << 1;
pub(super) const UNDERLINE: i64 = 1 << 2;
pub(super) const SMALLCAPS: i64 = 1 << 4;

const ALIGN_MIDDLE: i64 = 1;
const ALIGN_RIGHT: i64 = 2;
const ALIGN_JUSTIFY: i64 = 3;
const ALIGN_FLUSH: i64 = 4;
const OVERFLOW_SCALE: i64 = 1;
pub(super) const OVERFLOW_TRUNCATE: i64 = 2;
const SCALE_ITERATIONS: i64 = 20;

#[derive(Clone, Copy, Default)]
pub(super) struct CharInfo {
    pub kern: f32,
    pub mat_nr: i64,
    pub flag: i64,
}

#[derive(Clone, Copy, Default)]
struct TextBox {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Datablock settings and text the layout depends on.
pub(super) struct TextSettings {
    pub text: Vec<char>,
    /// One entry per character and the terminator.
    pub info: Vec<CharInfo>,
    boxes: Vec<TextBox>,
    pub fsize: f32,
    linedist: f32,
    spacing: f32,
    wordspace: f32,
    pub shear: f32,
    pub smallcaps_scale: f32,
    pub ulpos: f32,
    pub ulheight: f32,
    xof: f32,
    yof: f32,
    spacemode: i64,
    align_y: i64,
    pub overflow: i64,
}

impl TextSettings {
    /// Settings of the ephemeral FONT curve used by String to Curves.
    pub fn from_node(text: Vec<char>, options: super::node_text::NodeTextSettings) -> Self {
        let [spacing, wordspace, linedist] = options.spacing;
        let [w, h] = options.text_box;
        Self {
            info: vec![CharInfo::default(); text.len() + 1],
            text,
            boxes: vec![TextBox { w, h: if options.overflow == 0 { 0.0 } else { h }, ..TextBox::default() }],
            fsize: options.size.max(0.0),
            linedist,
            spacing,
            wordspace,
            shear: 0.0,
            smallcaps_scale: 0.75,
            ulpos: 0.0,
            ulheight: 0.0,
            xof: 0.0,
            yof: 0.0,
            spacemode: i64::from(options.alignment[0]),
            align_y: i64::from(options.alignment[1]),
            overflow: i64::from(options.overflow),
        }
    }

    pub fn spacing(&self) -> f32 {
        self.spacing
    }

    pub fn read(curve: Value<'_>, text: Vec<char>) -> Option<Self> {
        let fsize = curve.float("fsize");
        if !fsize.is_finite() || fsize <= 0.0 {
            return None;
        }
        let totbox = curve.int("totbox").max(0) as usize;
        let mut boxes: Vec<TextBox> = curve
            .array("tb")
            .take(totbox)
            .map(|b| TextBox { x: b.float("x"), y: b.float("y"), w: b.float("w"), h: b.float("h") })
            .collect();
        if boxes.is_empty() {
            boxes.push(TextBox::default());
        }
        let mut info: Vec<CharInfo> = curve
            .array("strinfo")
            .take(text.len() + 1)
            .map(|v| CharInfo { kern: v.float("kern"), mat_nr: v.int("mat_nr"), flag: v.int("flag") })
            .collect();
        info.resize(text.len() + 1, CharInfo::default());
        Some(Self {
            text,
            info,
            boxes,
            fsize,
            linedist: curve.float("linedist"),
            spacing: curve.float("spacing"),
            wordspace: curve.float("wordspace"),
            shear: curve.float("shear"),
            smallcaps_scale: curve.float("smallcaps_scale"),
            ulpos: curve.float("ulpos"),
            ulheight: curve.float("ulheight"),
            xof: curve.float("xof"),
            yof: curve.float("yof"),
            spacemode: curve.int("spacemode"),
            align_y: curve.int("align_y"),
            overflow: curve.int("overflow"),
        })
    }
}

/// The text's regular, bold, italic and bold italic faces.
pub(super) struct Faces(pub [Arc<Face>; 4]);

impl Faces {
    pub fn index(flag: i64) -> usize {
        (flag & (BOLD | ITALIC)) as usize
    }

    pub fn face(&self, flag: i64) -> &Arc<Face> {
        &self.0[Self::index(flag)]
    }

    pub fn primary_metrics(&self) -> Metrics {
        self.0[0].metrics
    }
}

/// A character: its glyph, or the placeholder Blender draws for a missing one.
pub(super) fn character(faces: &Faces, flag: i64, ch: char, placeholders: &[Arc<VChar>; 2]) -> Arc<VChar> {
    faces
        .face(flag)
        .vchar(ch)
        .unwrap_or_else(|| placeholders[usize::from(ch != ' ')].clone())
}

/// The space and hollow box placeholders of the primary face's metrics.
pub(super) fn placeholders(metrics: Metrics) -> [Arc<VChar>; 2] {
    let ascent = metrics.ascent();
    let line_width = (0.05 * f64::from(metrics.em_ratio)) as f32;
    let factor_x = 0.9f32;
    let factor_y = (0.9 - f64::from(line_width * 2.0)) as f32;
    let margin = ((1.0 - f64::from(factor_x)) / 2.0) as f32;
    let width = 0.5 * metrics.em_ratio;
    let space = VChar { width, bounds: [0.0; 4], contours: Vec::new() };
    let contour = |index: usize| {
        let mut xmin = width * margin;
        let mut xmax = (f64::from(width) * 1.0 - f64::from(margin)) as f32;
        let mut ymin = 0.0f32;
        let mut ymax = ascent * factor_y;
        if index == 1 {
            xmin += line_width;
            xmax -= line_width;
            ymin += line_width;
            ymax -= line_width;
        }
        let mut corners = [[xmin, ymin], [xmin, ymax], [xmax, ymax], [xmax, ymin]];
        if index == 1 {
            corners.reverse();
        }
        corners
            .iter()
            .map(|&[x, y]| crate::curves::BezData {
                vec: [[x, y, 0.0]; 3],
                tilt: 0.0,
                radius: 1.0,
                h1: 2,
                h2: 2,
            })
            .collect::<Vec<_>>()
    };
    let boxed = VChar { width, bounds: [0.0; 4], contours: vec![contour(0), contour(1)] };
    [Arc::new(space), Arc::new(boxed)]
}

#[derive(Clone, Copy, Default)]
pub(super) struct CharPos {
    /// Position in font-size units.
    pub offset: [f32; 2],
    pub rotate: f32,
    pub line: usize,
    charnr: i64,
    pub wordnr: i64,
    do_break: bool,
    is_wrap: bool,
    pub overflow: bool,
    pub smallcaps: bool,
    /// Advance of the character, for cursor placement.
    pub width: f32,
}

impl CharPos {
    pub fn is_wrap(&self) -> bool {
        self.is_wrap
    }
}

pub(super) struct Layout {
    /// One per character and one for the terminator.
    pub chars: Vec<CharPos>,
    pub font_size: f32,
    /// Characters of each filled text box.
    boxes: Vec<std::ops::Range<usize>>,
    line_dist: f32,
    on_path: bool,
}

/// A path for text on a curve: sampled points and the object scale applied to them.
pub(super) struct TextPath {
    pub points: Vec<[f32; 3]>,
    pub cyclic: bool,
    pub scale: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Init,
    Bisect,
    ScaleOnce,
    Done,
}

struct Iteration {
    iteration: i64,
    scale_to_fit: f32,
    bisect: [f32; 2],
    status: Status,
    word_wrap: bool,
}

#[derive(Clone, Copy)]
struct Line {
    x_min: f32,
    x_max: f32,
    char_nr: i64,
    wspace_nr: i64,
}

/// Independent explicit lines can be reused before alignment and path
/// placement. Preserve the exact incoming offsets: recomputing coordinates
/// relative to zero would change rounding in the glyph tessellator.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LineContext {
    faces: [u64; 4],
    margins: [u32; 2],
    y: u32,
    spacing: u32,
    wordspace: u32,
    smallcaps: u32,
    in_space: bool,
}

type LineChar = (char, i64, u32);

struct CachedLine {
    context: LineContext,
    input: Vec<LineChar>,
    chars: Vec<CharPos>,
    line: Line,
    words: i64,
}

#[derive(Default)]
struct LineCache {
    lines: rustc_hash::FxHashMap<u64, Arc<CachedLine>>,
    chars: usize,
}

impl LineCache {
    fn shared() -> &'static Mutex<Self> {
        static CACHE: OnceLock<Mutex<LineCache>> = OnceLock::new();
        CACHE.get_or_init(Mutex::default)
    }

    fn insert(&mut self, key: u64, line: CachedLine) {
        const CAPACITY: usize = 400_000;
        if line.input.len() > CAPACITY {
            return;
        }
        if self.chars + line.input.len() > CAPACITY {
            self.lines.clear();
            self.chars = 0;
        }
        self.chars += line.input.len();
        if let Some(old) = self.lines.insert(key, Arc::new(line)) {
            self.chars -= old.input.len();
        }
    }
}

fn safe_divide(a: f32, b: f32) -> f32 {
    if b != 0.0 { a / b } else { 0.0 }
}

impl Layout {
    pub fn new(
        settings: &TextSettings,
        faces: &Faces,
        placeholders: &[Arc<VChar>; 2],
        path: Option<&TextPath>,
    ) -> Self {
        let mut data = Iteration {
            iteration: settings.boxes.len() as i64 * SCALE_ITERATIONS,
            scale_to_fit: 1.0,
            bisect: [0.0, 0.0],
            status: Status::Init,
            word_wrap: true,
        };
        loop {
            let layout = Self::pass(settings, faces, placeholders, path, &mut data);
            if !matches!(data.status, Status::ScaleOnce | Status::Bisect) {
                return layout;
            }
        }
    }

    fn pass(
        s: &TextSettings,
        faces: &Faces,
        placeholders: &[Arc<VChar>; 2],
        path: Option<&TextPath>,
        data: &mut Iteration,
    ) -> Self {
        let font_size = s.fsize * data.scale_to_fit;
        let word_wrap = data.word_wrap;
        let slen = s.text.len();
        let metrics = faces.primary_metrics();
        let offset_scale = [safe_divide(s.xof, font_size), safe_divide(s.yof, font_size)];
        let scale = safe_divide(1.0, font_size);
        let textbox = |i: usize| {
            let b = s.boxes[i];
            TextBox { x: b.x * scale, y: b.y * scale, w: b.w * scale, h: b.h * scale }
        };
        let totbox = s.boxes.len();
        let mut i_textbox = vec![0usize; totbox + 1];
        let mut chars = vec![CharPos::default(); slen + 1];
        let mut lines: Vec<Line> = Vec::new();
        let linedist = s.linedist;
        let mut curbox = 0;
        let mut tb = textbox(0);
        let use_textbox = tb.w != 0.0;
        let margin_x = |tb: &TextBox| offset_scale[0] + tb.x;
        let margin_y = |tb: &TextBox| offset_scale[1] + tb.y;
        let mut offset = [margin_x(&tb), margin_y(&tb)];
        let mut offset_x_base = margin_x(&tb);
        let mut base: Option<Arc<VChar>> = None;
        let (mut base_ymax, mut base_ymin) = (0.0f32, 0.0f32);
        let contract = s.spacing < 1.0;
        let xtrax = if contract { s.spacing - 1.0 } else { 0.5 * s.spacing - 0.5 };
        let extra = |w: f32| if contract { xtrax * w } else { xtrax };
        let (mut cnr, mut lnr, mut wsnr, mut wnr) = (0i64, 0usize, 0i64, 0i64);
        let mut in_space = true;
        let mut last_line: Option<usize> = None;
        let mut current_length = 0.0f32;
        let mut longest_length = 0.0f32;
        let mut twidth = 0.0f32;
        let char_at = |i: usize| s.text.get(i).copied().unwrap_or('\0');
        let line_input = |i: usize| {
            let info = s.info[i];
            (char_at(i), info.flag & (BOLD | ITALIC | SMALLCAPS), info.kern.to_bits())
        };
        // An unbounded text box has no wrapping, flow, or scale-to-fit state
        // that can carry over to the next line.
        let cache_lines = tb.w == 0.0 && tb.h == 0.0 && slen >= 256;
        let mut pending = None;
        let mut i = 0;
        while i <= slen {
            if cache_lines && pending.is_none() {
                let end = i + s.text[i..].iter().position(|&ch| ch == '\n').unwrap_or(slen - i);
                let range = i..end + 1;
                let context = LineContext {
                    faces: std::array::from_fn(|k| faces.0[k].id),
                    margins: [offset[0].to_bits(), tb.x.to_bits()],
                    y: offset[1].to_bits(),
                    spacing: s.spacing.to_bits(),
                    wordspace: s.wordspace.to_bits(),
                    smallcaps: s.smallcaps_scale.to_bits(),
                    in_space,
                };
                let mut hash = rustc_hash::FxHasher::default();
                context.hash(&mut hash);
                for j in range.clone() {
                    line_input(j).hash(&mut hash);
                }
                let key = hash.finish();
                let hit = LineCache::shared().lock().unwrap_or_else(|e| e.into_inner())
                    .lines.get(&key).cloned();
                if let Some(hit) = hit.filter(|hit| {
                    hit.context == context && hit.input.iter().copied().eq(range.clone().map(line_input))
                }) {
                    for (out, cached) in chars[range.clone()].iter_mut().zip(&hit.chars) {
                        *out = *cached;
                        out.line = lnr;
                        out.wordnr += wnr;
                    }
                    lines.push(hit.line);
                    wnr += hit.words;
                    offset[1] -= linedist;
                    in_space = end < slen;
                    lnr += 1;
                    i = end + 1;
                    continue;
                }
                pending = Some((range, wnr, context, key));
            }
            let info = s.info[i];
            let mut ch = char_at(i);
            if info.flag & SMALLCAPS != 0 {
                let upper = ch.to_uppercase().next().unwrap_or(ch);
                if upper != ch {
                    chars[i].smallcaps = true;
                }
                ch = upper;
            }
            let che = (ch != '\n' && ch != '\0').then(|| character(faces, info.flag, ch, placeholders));
            let is_space = matches!(ch, ' ' | '\n' | '\r' | '\t');
            if is_space && !in_space {
                wnr += 1;
            }
            in_space = is_space;
            chars[i].wordnr = wnr;
            twidth = che.as_ref().map_or(0.0, |c| {
                if chars[i].smallcaps { c.width * s.smallcaps_scale } else { c.width }
            });
            chars[i].width = twidth;

            if tb.w != 0.0 && !chars[i].do_break {
                let available = offset_scale[0] + tb.w;
                let used = (offset[0] - tb.x) + twidth;
                if word_wrap && used > available {
                    let mut broke = false;
                    let mut j = i;
                    while char_at(j) != '\n' && !chars[j].do_break {
                        if j == 0 {
                            if i == slen {
                                tb.h = 0.0;
                            }
                            break;
                        }
                        if matches!(char_at(j), ' ' | '-') {
                            cnr -= (i - (j - 1)) as i64;
                            if char_at(j) == ' ' {
                                wsnr -= 1;
                            }
                            if char_at(j) == '-' {
                                wsnr += 1;
                            }
                            i = j - 1;
                            offset[0] = chars[i].offset[0];
                            wnr = chars[i].wordnr;
                            chars[i + 1].do_break = true;
                            chars[i + 1].is_wrap = true;
                            broke = true;
                            break;
                        }
                        j -= 1;
                    }
                    if broke {
                        if tb.h == 0.0 {
                            chars[i + 1].overflow = true;
                        }
                        continue;
                    }
                }
            }

            if ch == '\n' || ch == '\0' || chars[i].do_break {
                chars[i].offset = offset;
                chars[i].line = lnr;
                chars[i].charnr = cnr;
                offset[1] -= linedist;
                let line = Line {
                    x_min: (offset[0] - extra(twidth)) - tb.x,
                    x_max: tb.w,
                    char_nr: cnr,
                    wspace_nr: wsnr,
                };
                if lines.len() > lnr {
                    lines[lnr] = line;
                } else {
                    lines.push(line);
                }
                if tb.h != 0.0 && -(offset[1] - tb.y) > (tb.h - linedist) - offset_scale[1] {
                    if totbox > curbox + 1 {
                        curbox += 1;
                        i_textbox[curbox] = i + 1;
                        tb = textbox(curbox);
                        offset[1] = margin_y(&tb);
                    } else if last_line.is_none() {
                        last_line = Some(lnr + 1);
                        chars[i].overflow = true;
                    }
                }
                current_length += offset[0] - margin_x(&tb);
                if chars[i].do_break {
                    current_length += twidth;
                } else {
                    longest_length = longest_length.max(current_length);
                    current_length = 0.0;
                }
                offset[0] = margin_x(&tb);
                offset_x_base = margin_x(&tb);
                base = None;
                (base_ymax, base_ymin) = (0.0, 0.0);
                lnr += 1;
                cnr = 0;
                wsnr = 0;
                if let Some((range, words_before, context, key)) = pending.take() {
                    let cached = CachedLine {
                        context,
                        input: range.clone().map(line_input).collect(),
                        chars: chars[range].iter().map(|c| CharPos {
                            wordnr: c.wordnr - words_before,
                            ..*c
                        }).collect(),
                        line: lines[lnr - 1],
                        words: wnr - words_before,
                    };
                    LineCache::shared().lock().unwrap_or_else(|e| e.into_inner()).insert(key, cached);
                }
            } else if ch == '\t' {
                chars[i].offset = offset;
                chars[i].line = lnr;
                chars[i].charnr = cnr;
                cnr += 1;
                let tab = offset[0] - margin_x(&tb) + 0.01;
                let tab = 2.0 * (tab / 2.0).ceil();
                offset[0] = margin_x(&tb) + tab;
                offset_x_base = offset[0];
                base = None;
                (base_ymax, base_ymin) = (0.0, 0.0);
            } else if let Some(che) = che.as_ref().filter(|_| twidth == 0.0 && ch.width() == Some(0)) {
                // Combining mark over the previous base character.
                let center = (offset_x_base + offset[0]) * 0.5;
                chars[i].offset = [center - (che.bounds[0] + che.bounds[1]) * 0.5, offset[1]];
                if let Some(base) = &base {
                    let (mark_min, mark_max) = (che.bounds[2], che.bounds[3]);
                    let mark_height = mark_max - mark_min;
                    let base_mid = (base.bounds[2] + base.bounds[3]) * 0.5;
                    let mark_mid = (mark_min + mark_max) * 0.5;
                    let gap = metrics.em_ratio / 16.0;
                    if mark_mid > base_mid {
                        base_ymax += gap;
                        let mut y = base_ymax - mark_min;
                        if (gap > 0.0) != (y > 0.0) {
                            let correction = -y * 0.5;
                            base_ymax += correction;
                            y += correction;
                        }
                        base_ymax += mark_height;
                        chars[i].offset[1] += y;
                    } else {
                        base_ymin -= gap;
                        let mut y = base_ymin - mark_max;
                        if (gap > 0.0) == (y > 0.0) {
                            base_ymin -= y;
                            y = 0.0;
                        }
                        base_ymin -= mark_height;
                        chars[i].offset[1] += y;
                    }
                }
                chars[i].line = lnr;
                chars[i].charnr = cnr;
                cnr += 1;
            } else {
                chars[i].offset = offset;
                chars[i].line = lnr;
                chars[i].charnr = cnr;
                cnr += 1;
                let wsfac = if ch == ' ' {
                    wsnr += 1;
                    s.wordspace
                } else {
                    1.0
                };
                offset_x_base = offset[0];
                base_ymax = che.as_ref().map_or(0.0, |c| c.bounds[3]);
                base_ymin = che.as_ref().map_or(0.0, |c| c.bounds[2]);
                base = che.clone();
                offset[0] += (twidth * wsfac * (1.0 + (info.kern / 40.0))) + extra(twidth);
            }
            i += 1;
        }
        current_length += offset[0] + twidth - margin_x(&tb);
        longest_length = longest_length.max(current_length);
        let line_count = lnr;

        align_horizontal(s, &mut chars, &mut lines, offset_scale[0], use_textbox);

        let mut boxes = Vec::new();
        if tb.h != 0.0 {
            for index in 0..totbox {
                let start = i_textbox[index];
                let next = i_textbox[index + 1];
                let is_last = next == 0 || next == slen + 1;
                let end = if is_last { slen } else { next - 1 };
                boxes.push(start..end + 1);
                if is_last {
                    break;
                }
            }
        } else {
            boxes.push(0..slen + 1);
        }
        if s.align_y != 0 {
            let ascent = metrics.ascent();
            if tb.h != 0.0 {
                for (index, range) in boxes.iter().enumerate() {
                    let (first, last) = (range.start, range.end - 1);
                    let mut count = chars[last].line as i64 - chars[first].line as i64 + 1;
                    if s.overflow == OVERFLOW_TRUNCATE
                        && index == totbox - 1
                        && let Some(last_line) = last_line
                    {
                        count = last_line as i64 - chars[first].line as i64;
                    }
                    tb = textbox(index);
                    let origin = 1.0f32;
                    let count = count as f32;
                    let yoff = match s.align_y {
                        1 => origin - ascent,
                        2 => (((metrics.em_ratio + (count - 1.0) * linedist) * 0.5) - ascent) - (tb.h * 0.5) + origin,
                        3 => origin + ((count - 1.0) * linedist) - tb.h,
                        4 => origin + ((count - 1.0) * linedist) - tb.h + metrics.descent(),
                        _ => 0.0,
                    };
                    for c in &mut chars[first..=last] {
                        c.offset[1] += yoff;
                    }
                }
            } else {
                let count = line_count as f32;
                let yoff = match s.align_y {
                    1 => -ascent,
                    2 => ((metrics.em_ratio + (count - 1.0) * linedist) * 0.5) - ascent,
                    3 => (count - 1.0) * linedist,
                    4 => (count - 1.0) * linedist + metrics.descent(),
                    _ => 0.0,
                };
                for c in &mut chars {
                    c.offset[1] += yoff;
                }
            }
        }

        if let Some(path) = path {
            place_on_path(s, &mut chars, path, font_size);
        }

        // Scale-to-fit.
        let overflows = last_line.is_some_and(|l| line_count > l);
        if data.status == Status::ScaleOnce {
            data.status = Status::Done;
        } else if s.overflow != OVERFLOW_SCALE || (tb.h == 0.0 && tb.w == 0.0) {
        } else if totbox == 1 && (tb.w == 0.0 || tb.h == 0.0) {
            if tb.w == 0.0 {
                if overflows {
                    data.scale_to_fit = tb.h / (line_count as f32 * linedist);
                    data.status = Status::ScaleOnce;
                    data.word_wrap = false;
                }
            } else if tb.h == 0.0 && longest_length > tb.w {
                data.scale_to_fit = tb.w / longest_length;
                data.status = Status::ScaleOnce;
                data.word_wrap = false;
            }
        } else if data.status == Status::Init {
            let valid = s.boxes[..=curbox].iter().all(|b| b.w != 0.0 && b.h != 0.0);
            if valid && overflows {
                data.bisect = [tb.h / (line_count as f32 * linedist), 1.0];
                data.status = Status::Bisect;
            }
        } else {
            let mut valid = false;
            if overflows {
                data.bisect[1] = data.scale_to_fit;
            } else {
                data.bisect[0] = data.scale_to_fit;
                valid = true;
            }
            data.scale_to_fit = (data.bisect[1] + data.bisect[0]) * 0.5;
            let exhausted = data.iteration == 0;
            data.iteration -= 1;
            if exhausted || (data.bisect[1] - data.bisect[0]) < (s.fsize * 0.0001) {
                if valid {
                    data.status = Status::Done;
                } else {
                    data.scale_to_fit = data.bisect[0];
                    data.status = Status::ScaleOnce;
                }
            }
        }

        Self {
            chars,
            font_size,
            boxes,
            line_dist: ((linedist - 0.5) / 2.0) * font_size,
            on_path: path.is_some(),
        }
    }

    /// Absolute position of a character.
    pub fn position(&self, i: usize) -> [f32; 2] {
        self.chars[i].offset.map(|v| v * self.font_size)
    }

    pub fn move_cursor(&self, index: usize, step: i32, line_end: bool) -> Option<usize> {
        let current = self.chars.get(index)?.line;
        let start = self.chars.partition_point(|p| p.line < current);
        let end = self.chars.partition_point(|p| p.line <= current) - 1;
        if step == 0 {
            return Some(if line_end { end } else { start });
        }
        let last = self.chars.last()?.line;
        if step < 0 && current == 0 || step > 0 && current == last {
            return Some(index);
        }
        let line = current as i64 + i64::from(step);
        if line < 0 {
            return Some(0);
        }
        if line as usize > last {
            return Some(self.chars.len() - 1);
        }
        let line = line as usize;
        let begin = self.chars.partition_point(|p| p.line < line);
        let end = self.chars.partition_point(|p| p.line <= line) - 1;
        Some((begin + index - start).min(end))
    }

    /// The insertion position nearest `point`, as `BKE_vfont_cursor_to_text_index`.
    pub fn cursor(&self, text: &[char], point: [f32; 2]) -> Option<usize> {
        let slen = self.chars.len().checked_sub(1)?;
        if slen == 0 {
            return None;
        }
        let distance = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2);
        if self.on_path {
            return (0..=slen).min_by(|&a, &b| {
                distance(self.position(a), point).total_cmp(&distance(self.position(b), point))
            });
        }
        let box_distance = |range: &std::ops::Range<usize>| {
            let (lo, hi) = range.clone().fold(([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]), |(lo, hi), i| {
                let p = self.position(i);
                (
                    std::array::from_fn(|a| lo[a].min(p[a])),
                    std::array::from_fn::<f32, 2, _>(|a| hi[a].max(p[a])),
                )
            });
            distance(point, std::array::from_fn(|a| point[a].clamp(lo[a], hi[a])))
        };
        let range = self
            .boxes
            .iter()
            .min_by(|a, b| box_distance(a).total_cmp(&box_distance(b)))?
            .clone();
        let (begin, end) = (range.start, range.end - 1);
        let mut i = begin;
        while i <= end && point[1] < self.position(i)[1] - self.line_dist {
            i += 1;
        }
        i = i.min(end);
        let line = self.chars[i].line;
        while i > begin && self.chars[i - 1].line == line {
            i -= 1;
        }
        while i <= end && self.chars[i].line == line {
            let c = self.chars[i];
            let width = c.width;
            let ch = text.get(i).copied().unwrap_or('\0');
            if width == 0.0 && ch.width() == Some(0) {
                i += 1;
                continue;
            }
            if point[0] <= (c.offset[0] + width / 2.0) * self.font_size {
                break;
            }
            i += 1;
        }
        i = i.min(end);
        if i > begin && self.chars[i].line != line {
            i -= 1;
        }
        Some(i)
    }
}

fn align_horizontal(s: &TextSettings, chars: &mut [CharPos], lines: &mut [Line], xof: f32, use_textbox: bool) {
    let slen = s.text.len();
    let char_at = |i: usize| s.text.get(i).copied().unwrap_or('\0');
    match s.spacemode {
        ALIGN_RIGHT | ALIGN_MIDDLE => {
            let half = s.spacemode == ALIGN_MIDDLE;
            for l in lines.iter_mut() {
                let x = (l.x_max - l.x_min) + xof;
                l.x_min = if half { x / 2.0 } else { x };
            }
            for c in chars.iter_mut() {
                c.offset[0] += lines.get(c.line).map_or(0.0, |l| l.x_min);
            }
        }
        ALIGN_FLUSH if use_textbox => {
            for l in lines.iter_mut() {
                l.x_min = (l.x_max - l.x_min) + xof;
                if l.char_nr > 1 {
                    l.x_min /= (l.char_nr - 1) as f32;
                }
            }
            for c in chars.iter_mut() {
                c.offset[0] += c.charnr as f32 * lines.get(c.line).map_or(0.0, |l| l.x_min);
            }
        }
        ALIGN_JUSTIFY if use_textbox => {
            let mut current = 0.0f32;
            // End of the run each character belongs to, found once per run.
            let mut j = 0;
            for i in 0..=slen {
                if j < i {
                    j = i;
                }
                while char_at(j) != '\0' && char_at(j) != '\n' && !chars[j].do_break && j < slen {
                    j += 1;
                }
                if char_at(j) != '\n' && chars[j].do_break {
                    if char_at(i) == ' ' && !chars[i].do_break {
                        let l = &lines[chars[i].line];
                        current += ((l.x_max - l.x_min) + xof) / l.wspace_nr as f32;
                    }
                    chars[i].offset[0] += current;
                }
                if char_at(i) == '\n' || chars[i].do_break {
                    current = 0.0;
                }
            }
        }
        _ => {}
    }
}

/// Bend the text along the path (`cu.textoncurve`).
fn place_on_path(s: &TextSettings, chars: &mut [CharPos], path: &TextPath, font_size: f32) {
    let points = &path.points;
    let mut lengths = Vec::with_capacity(points.len());
    lengths.push(0.0f32);
    for pair in points.windows(2) {
        let length = (0..3).map(|a| (pair[1][a] - pair[0][a]).powi(2)).sum::<f32>().sqrt();
        lengths.push(lengths[lengths.len() - 1] + length);
    }
    let total = lengths[lengths.len() - 1];
    let sizefac = path.scale / font_size;
    if points.len() < 2 || total <= 0.0 || sizefac <= 0.0 {
        return;
    }
    let (min, max) = chars
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), c| (a.min(c.offset[0]), b.max(c.offset[0])));
    let size_x = max - min;
    let mut distfac = if size_x != 0.0 {
        let d = (sizefac * total) / size_x;
        if d > 1.0 { 1.0 / d } else { 1.0 }
    } else {
        0.0
    };
    let mut timeofs = 0.0f32;
    if distfac < 1.0 {
        match s.spacemode {
            ALIGN_RIGHT => timeofs = 1.0 - distfac,
            ALIGN_MIDDLE => timeofs = (1.0 - distfac) / 2.0,
            ALIGN_FLUSH => distfac = 1.0,
            _ => {}
        }
    }
    if size_x != 0.0 {
        distfac /= size_x;
    }
    timeofs += distfac * s.xof;
    let cyclic = path.cyclic;
    let segment = |time: f32| {
        let j = lengths.partition_point(|&l| l <= total * time).clamp(1, points.len() - 1);
        let f = (time * total - lengths[j - 1]) / (lengths[j] - lengths[j - 1]).max(f32::MIN_POSITIVE);
        (j, f)
    };
    let neighbor = |i: isize| {
        if cyclic {
            points[i.rem_euclid((points.len() - 1) as isize) as usize]
        } else {
            points[i.clamp(0, points.len() as isize - 1) as usize]
        }
    };
    for c in chars {
        let dtime = distfac * 0.5 * c.width;
        let ctime = (timeofs + distfac * (c.offset[0] - min)).clamp(0.0, 1.0);
        let (j, u) = segment(ctime);
        // Position is linear along the path; the direction is a cubic B-spline
        // derivative half the character's advance further.
        let mut ahead = ctime + dtime;
        if cyclic && !(0.0..=1.0).contains(&ahead) {
            ahead = ahead.rem_euclid(1.0);
        }
        let (k, f) = segment(ahead.clamp(0.0, 1.0));
        let f2 = f * f;
        let weights = [-0.5 * f2 + f - 0.5, 1.5 * f2 - 2.0 * f, -1.5 * f2 + f + 0.5, 0.5 * f2];
        let delta: [f32; 2] = std::array::from_fn(|axis| {
            (0..4).map(|i| neighbor(k as isize + i as isize - 2)[axis] * weights[i]).sum()
        });
        let angle = delta[1].atan2(delta[0]);
        c.rotate = -angle;
        let (sin, cos) = c.rotate.sin_cos();
        let oy = c.offset[1];
        c.offset = [
            (points[j - 1][0] + (points[j][0] - points[j - 1][0]) * u) * sizefac + sin * oy,
            (points[j - 1][1] + (points[j][1] - points[j - 1][1]) * u) * sizefac + cos * oy,
        ];
    }
}

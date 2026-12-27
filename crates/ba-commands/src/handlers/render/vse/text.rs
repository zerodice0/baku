use super::*;
use anyhow::{Context as _, ensure};
use ba_edit::vse_text::{Font, Glyph};
use std::collections::HashMap;

struct Layout {
    glyphs:HashMap<char,Glyph>,
    lines:Vec<Line>,
    width:f32,
    height:f32,
    line_height:f32,
    distance:f32,
    descender:f32,
    box_y:f32,
    box_height:f32,
    x:f32,y:f32,align:f32,
}
struct Line {
    glyphs: Vec<(char, f32, usize)>,
    width: f32,
    start: usize,
    end: usize,
    end_x: f32,
}
impl Layout {
    fn left(&self,line:&Line)->f32{self.x+(self.width-line.width)*self.align}
}

fn layout(
    d: Record<'_>,
    w: usize,
    h: usize,
    ratio: f32,
    blend: &Path,
    resolve: Option<&dyn Fn(&Path) -> anyhow::Result<PathBuf>>,
) -> anyhow::Result<Layout> {
    let flags = d.int("flag");
    let px = d.float("text_size") * ratio;
    let raw = d.string("text_ptr");
    ensure!(raw.len() <= 65536, "text strip exceeds layout limit");
    let font_data = if let Some(f) = d.follow("text_font") {
        if let Some(p) = f.follow("packedfile") {
            let len = p.int("size");
            let data = p.data("data").context("packed font bytes missing")?;
            ensure!(
                (1..=32 * 1024 * 1024).contains(&len),
                "packed font exceeds size limit"
            );
            Some(std::borrow::Cow::Borrowed(
                data.get(..len as usize).context("truncated packed font")?,
            ))
        } else {
            let path = media_path(blend, f.string("filepath"));
            let path = if let Some(resolve) = resolve { resolve(&path)? } else { path };
            ensure!(
                std::fs::metadata(&path)?.len() <= 32 * 1024 * 1024,
                "font file exceeds size limit"
            );
            Some(std::borrow::Cow::Owned(std::fs::read(&path)?))
        }
    } else {
        None
    };
    let mut font = Font::new(font_data.as_deref(), px, flags & 4 != 0, flags & 8 != 0)?;
    let mut glyphs = HashMap::<char, Glyph>::new();
    let mut coverage_bytes = 0usize;
    for ch in raw.chars().filter(|c| *c != '\n' && *c != '\r') {
        if let std::collections::hash_map::Entry::Vacant(entry) = glyphs.entry(ch) {
            let glyph = font.glyph(ch)?;
            coverage_bytes += glyph.coverage.len();
            ensure!(
                coverage_bytes <= 32 * 1024 * 1024,
                "text glyph memory limit"
            );
            entry.insert(glyph);
        }
    }
    let max = d.float("wrap_width");
    let limit = if max > 0.0 {
        (max * w as f32).trunc()
    } else {
        f32::INFINITY
    };
    let mut boundaries = Vec::new();
    let mut pen = 0.0;
    let mut space = None;
    for (index, ch) in raw.chars().enumerate() {
        let advance = glyphs.get(&ch).map_or(0.0, |glyph| glyph.advance);
        match ch {
            ' ' => space = Some((index, pen + advance)),
            '\n' => {
                boundaries.push(index);
                pen = 0.0;
                space = None;
            }
            _ if pen + advance > limit && space.is_some() => {
                if let Some((end, x)) = space.take() {
                    boundaries.push(end);
                    pen -= x;
                }
            }
            _ => {}
        }
        pen += advance;
    }
    let mut lines = Vec::with_capacity(boundaries.len() + 1);
    let mut line = Vec::new();
    let mut pen = 0.0;
    let mut start = 0;
    let mut boundary = boundaries.into_iter().peekable();
    for (index, ch) in raw.chars().chain(['\0']).enumerate() {
        if boundary.peek() == Some(&index) || ch == '\0' {
            let width = line.last().map_or(0.0, |&(ch, x, _)| {
                let g = &glyphs[&ch];
                x + g.advance.max(g.left as f32 + g.width as f32)
            });
            lines.push(Line { glyphs: std::mem::take(&mut line), width, start, end: index, end_x: pen });
            boundary.next();
            pen = 0.0;
            start = index + 1;
        } else if let Some(g) = glyphs.get(&ch) {
            line.push((ch, pen, index));
            pen += g.advance;
        }
    }
    let width = lines.iter().map(|row|row.width).fold(0.0_f32, f32::max);
    let line_height = font.line_height;
    let distance = if flags & 32 != 0 {
        d.float("abs_space_line").trunc()
    } else {
        (line_height * d.float("space_line")).trunc()
    };
    let height = line_height + distance * (lines.len().saturating_sub(1)) as f32;
    let [x, y] = d.floats::<2>("loc");
    let anchor = |n| match n {
        1 => 0.5,
        2 => 1.,
        _ => 0.,
    };
    let x = x * w as f32 - width * anchor(d.int("anchor_x"));
    let image_y = h as f32 - y * h as f32;
    let anchor_y = anchor(d.int("anchor_y"));
    let y = image_y - height * anchor_y;
    let box_height = font.bounds_height + distance * (lines.len().saturating_sub(1)) as f32;
    let box_y = image_y - box_height * anchor_y;
    Ok(Layout{glyphs,lines,width,height,line_height,distance,descender:font.descender,box_y,box_height,x,y,align:anchor(d.int("align"))})
}

pub(crate) fn preview_size(
    style: Record<'_>,
    canvas: [usize; 2],
    blend: &Path,
    resolve: &dyn Fn(&Path) -> anyhow::Result<PathBuf>,
) -> anyhow::Result<[f64; 2]> {
    let l = layout(style, canvas[0], canvas[1], 1., blend, Some(resolve))?;
    Ok([f64::from(l.width), f64::from(l.height)])
}

pub(crate) enum CursorLine {
    Start,
    End,
    Adjacent(isize),
}

pub(crate) fn move_cursor_line(
    d: Record<'_>,
    size: [usize; 2],
    index: usize,
    direction: CursorLine,
    blend: &Path,
    resolve: &dyn Fn(&Path) -> anyhow::Result<PathBuf>,
) -> anyhow::Result<usize> {
    let l = layout(d, size[0], size[1], 1.0, blend, Some(resolve))?;
    let row = l.lines.partition_point(|line| line.end < index).min(l.lines.len() - 1);
    let line = &l.lines[row];
    let next = match direction {
        CursorLine::Start => return Ok(line.start),
        CursorLine::End => return Ok(line.end),
        CursorLine::Adjacent(step) => row.saturating_add_signed(step).min(l.lines.len() - 1),
    };
    if next == row { return Ok(index); }
    let x = l.left(line) + line.glyphs.iter().find(|&&(_, _, i)| i == index).map_or(line.end_x, |&(_, x, _)| x);
    let next = &l.lines[next];
    let origin = l.left(next);
    Ok(next.glyphs.iter().map(|&(_, at, index)| (at, index)).chain([(next.end_x, next.end)])
        .min_by(|(a, _), (b, _)| (origin + a - x).abs().total_cmp(&(origin + b - x).abs()))
        .map_or(next.end, |(_, index)| index))
}

/// The caret segment and selected spans of a text strip as fractions of its text box, `x`
/// from the left and `y` from the bottom.
pub(crate) fn caret(
    d: Record<'_>,
    size: [usize; 2],
    cursor: usize,
    selection: [usize; 2],
    blend: &Path,
    resolve: &dyn Fn(&Path) -> anyhow::Result<PathBuf>,
) -> anyhow::Result<([[f64; 2]; 2], Vec<[f64; 4]>)> {
    let l = layout(d, size[0], size[1], 1.0, blend, Some(resolve))?;
    let row_of = |index: usize| l.lines.partition_point(|line| line.end < index).min(l.lines.len() - 1);
    let x_of = |row: usize, index: usize| {
        let line = &l.lines[row];
        l.left(line) + line.glyphs.iter().find(|g| g.2 == index).map_or(line.end_x, |g| g.1)
    };
    let top = |row: usize| l.y + row as f32 * l.distance;
    let unit = |x: f32, y: f32| [
        f64::from((x - l.x) / l.width.max(1.0)),
        f64::from(1.0 - (y - l.y) / l.height.max(1.0)),
    ];
    let row = row_of(cursor);
    let x = x_of(row, cursor);
    let caret = [unit(x, top(row) + l.line_height), unit(x, top(row))];
    let [a, b] = [selection[0].min(selection[1]), selection[0].max(selection[1])];
    let mut spans = Vec::new();
    if a < b {
        for row in row_of(a)..=row_of(b - 1) {
            let line = &l.lines[row];
            let from = x_of(row, a.max(line.start));
            let to = if b <= line.end { x_of(row, b) } else { l.left(line) + line.end_x };
            let [x0, y0] = unit(from, top(row) + l.line_height);
            let [x1, y1] = unit(to, top(row));
            spans.push([x0, y0, x1, y1]);
        }
    }
    Ok((caret, spans))
}

pub(crate) fn pick(
    d:Record<'_>,
    size:[usize;2],
    points:&[[f32;2]],
    blend:&Path,
    resolve:&dyn Fn(&Path)->anyhow::Result<PathBuf>,
)->anyhow::Result<(Vec<usize>,bool)>{
    let l=layout(d,size[0],size[1],1.,blend,Some(resolve))?;
    let mut selected=Vec::with_capacity(points.len());
    let mut inside=false;
    for (i,&[x,y]) in points.iter().enumerate(){
        if i==0{inside=x>=l.x&&x<=l.x+l.width.max(1.)&&y>=l.y&&y<=l.y+l.height;}
        let row=(((y-l.y-l.line_height*0.5)/l.distance.max(f32::EPSILON)).round().max(0.)as usize).min(l.lines.len()-1);
        let line=&l.lines[row];let x=x-l.left(line);
        selected.push(line.glyphs.iter().find_map(|&(ch,at,index)|(x<at+l.glyphs[&ch].advance*0.5).then_some(index)).unwrap_or(line.end));
    }
    Ok((selected,inside))
}

pub(super) fn render(
    d:Record<'_>,w:usize,h:usize,ratio:f32,blend:&Path,
    resolve:Option<&dyn Fn(&Path)->anyhow::Result<PathBuf>>,
)->anyhow::Result<Raster>{
    let flags=d.int("flag");
    let mut out=Raster::filled(w,h,[0.;4]);
    if d.string("text_ptr").is_empty()||d.float("text_size")*ratio<=0.{return Ok(out);}
    let l=layout(d,w,h,ratio,blend,resolve)?;
    let Layout {x,y,width,box_y,box_height,line_height,distance,..}=l;
    let mut mask = vec![0u8; w * h];
    for (j,line) in l.lines.iter().enumerate() {
        let ox=l.left(line).round() as i32;
        let baseline=h as i32-(h as f32-y-line_height-l.descender).round() as i32+(distance*j as f32) as i32;
        for &(ch,offset,_) in &line.glyphs {
            let g=&l.glyphs[&ch];
            let left = ox
                .saturating_add(offset.floor() as i32)
                .saturating_add(g.left);
            let top = baseline.saturating_sub(g.top);
            for row in 0..g.height {
                let yy = top.saturating_add(row as i32);
                if yy < 0 || yy >= h as i32 {
                    continue;
                }
                for col in 0..g.width {
                    let xx = left.saturating_add(col as i32);
                    if xx < 0 || xx >= w as i32 {
                        continue;
                    }
                    let v = u32::from(g.coverage[row * g.width + col]);
                    let p = &mut mask[yy as usize * w + xx as usize];
                    *p = (v + (u32::from(*p) * (255 - v) + 127) / 255) as u8;
                }
            }
        }
    }
    let bounds = [
        (x as i32, (x + width) as i32),
        (box_y as i32, (box_y + box_height) as i32),
    ];
    let rgba = d.floats::<4>("color");
    let outline = d.floats::<4>("outline_color");
    let grow = (line_height * 0.5 * d.float("outline_width")) as i32;
    let bounds = if flags & 16 != 0 && grow >= 1 && outline[3] > 0. {
        let bounds = pad(bounds, grow + 1, (w, h));
        draw_outline(&mut out, &mask, bounds, grow, outline, rgba[3]);
        bounds
    } else {
        bounds
    };
    for (p, a) in out.pixels_mut().iter_mut().zip(mask) {
        if a != 0 {
            *p = byte_pixel(color::over(*p, ink(rgba, f32::from(a) / 255.), 1.));
        }
    }
    if flags & 1 != 0 {
        let (sin, cos) = d.float("shadow_angle").sin_cos();
        let shift = d.float("shadow_offset");
        let offset = [(cos * line_height * shift) as i32, (-sin * line_height * shift) as i32];
        draw_shadow(&mut out, bounds, offset, d.floats::<4>("shadow_color"),
            line_height * 0.5 * d.float("shadow_blur"));
    }
    if flags & 2 != 0 {
        let margin = (d.float("box_margin").max(0.) * w as f32).trunc();
        let left = (x - margin) as i32;
        let right = (x + width + margin) as i32;
        let low = (h as f32 - box_y - box_height - margin) as i32;
        let high = (h as f32 - box_y + margin) as i32;
        let radius = d.float("box_roundness").clamp(0., 1.) * (high - low) as f32 / 2.;
        let [left, right] = [left.clamp(0, w as i32), right.clamp(0, w as i32)];
        let [low, high] = [low.clamp(0, h as i32), high.clamp(0, h as i32)];
        let radius = radius.min((right - left).min(high - low).max(0) as f32 / 2.);
        let rgba = d.floats::<4>("box_color");
        let dst = out.pixels_mut();
        for yy in low..high {
            for xx in left..right {
                let edge = |value: i32, min: i32, max: i32| {
                    let v = value as f32;
                    if v < min as f32 + radius { Some((v - (min as f32 + radius - 1.)).abs()) }
                    else if v >= max as f32 - radius { Some((v - (max as f32 - radius)).abs()) }
                    else { None }
                };
                let c = match (edge(xx, left, right), edge(yy, low, high)) {
                    (Some(dx), Some(dy)) => (radius-(dx.powf(2.1)+dy.powf(2.1)).powf(1./2.1)).clamp(0.,1.),
                    _ => 1.,
                };
                let p = &mut dst[(h - 1 - yy as usize) * w + xx as usize];
                *p = byte_pixel(color::over(ink(rgba, c), *p, 1.));
            }
        }
    }
    Ok(out)
}

type Bounds = [(i32, i32); 2];

fn pad(bounds: Bounds, radius: i32, (w, h): (usize, usize)) -> Bounds {
    let [x, y] = bounds;
    let clip = |(a, b): (i32, i32), extent| {
        ((a.saturating_sub(radius)).clamp(0, extent), (b.saturating_add(radius)).clamp(0, extent))
    };
    [clip(x, w as i32 - 1), clip(y, h as i32 - 1)]
}

fn draw_outline(out: &mut Raster, mask: &[u8], [(x0,x1),(y0,y1)]: Bounds,
    grow: i32, ink_color: Pixel, text_alpha: f32,
) {
    let (w, h) = (out.w, out.h);
    if x1 < x0 || y1 < y0 { return; }
    let stride = (x1 - x0 + 1) as usize;
    let mut previous = vec![[i32::MIN; 2]; stride * (y1 - y0 + 1) as usize];
    let mut next = previous.clone();
    let mut spacing = 1;
    // Blender seeds with a one-pixel pass, then runs progressively smaller jumps.
    for seed in [true, false] {
        if !seed { spacing = (grow as u32).next_power_of_two() as i32 / 2; }
        while spacing != 0 {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let mut best = [i32::MIN; 2];
                    let mut distance = f32::INFINITY;
                    // Reverse Y traversal within the neighborhood for Blender's bottom-up coordinates.
                    for sy in [y + spacing, y, y - spacing] {
                        for sx in [x - spacing, x, x + spacing] {
                            let point = if seed {
                                if sx < 0 || sy < 0 || sx as usize >= w || sy as usize >= h
                                    || mask[sy as usize * w + sx as usize] < 128 { continue; }
                                [sx, sy]
                            } else {
                                if sx < x0 || sx > x1 || sy < y0 || sy > y1 { continue; }
                                previous[(sy-y0) as usize * stride + (sx-x0) as usize]
                            };
                            if point[0] == i32::MIN { continue; }
                            let d = ((point[0]-x) as f32).powi(2) + ((point[1]-y) as f32).powi(2);
                            if d < distance {
                                distance = d;
                                best = point;
                            }
                        }
                    }
                    next[(y-y0) as usize * stride + (x-x0) as usize] = best;
                }
            }
            std::mem::swap(&mut previous, &mut next);
            spacing /= 2;
        }
    }
    let pixels = out.pixels_mut();
    for (y, row) in previous.chunks_exact(stride).enumerate() {
        let start = (y0 as usize + y) * w + x0 as usize;
        for (x, &[sx,sy]) in row.iter().enumerate() {
            if sx == i32::MIN { continue; }
            let a = mask[start + x];
            if a == 255 { continue; }
            let dx = (sx - x0 - x as i32) as f32;
            let dy = (sy - y0 - y as i32) as f32;
            let distance = (dx*dx + dy*dy).sqrt();
            let coverage = (grow as f32 + 1. - distance).clamp(0., 1.)
                * (1. - f32::from(a) / 255. * (1. - text_alpha));
            pixels[start + x] = byte_pixel(ink(ink_color, coverage));
        }
    }
}

fn draw_shadow(out: &mut Raster, mut bounds: Bounds, [dx,dy]: [i32; 2], rgba: Pixel, radius: f32) {
    let (w, h) = (out.w, out.h);
    bounds[0].0 += dx;
    bounds[0].1 += dx;
    bounds[1].0 += dy;
    bounds[1].1 += dy;
    let source = pad(bounds, 1, (w, h));
    let half = if radius >= 1. { (radius + 0.5) as i32 } else { 0 };
    let [(x0,x1),(y0,y1)] = if half > 0 { pad(source, half + 1, (w, h)) } else { source };
    if x1 < x0 || y1 < y0 { return; }
    let stride = (x1-x0+1) as usize;
    let rows = (y1-y0+1) as usize;
    let mut alpha = vec![0u8; stride * rows];
    let [(sx0,sx1),(sy0,sy1)] = source;
    for y in sy0..=sy1 {
        let yy = (y-dy).clamp(0,h as i32-1) as usize;
        for x in sx0..=sx1 {
            let xx = (x-dx).clamp(0,w as i32-1) as usize;
            alpha[(y-y0) as usize * stride + (x-x0) as usize] = color::byte(out.pixel(yy*w+xx)[3]);
        }
    }
    if half > 0 {
        let mut kernel = (-half..=half).map(|d| (-0.5 * (d as f32 * (3. / radius)).powi(2)).exp()).collect::<Vec<_>>();
        let norm = kernel.iter().copied().sum::<f32>().recip();
        kernel.iter_mut().for_each(|k| *k *= norm);
        let mut tmp = vec![0u8; alpha.len()];
        shadow_blur(&alpha, &mut tmp, &kernel, stride, rows, false);
        shadow_blur(&tmp, &mut alpha, &kernel, stride, rows, true);
    }
    let pixels = out.pixels_mut();
    for (y, row) in alpha.chunks_exact(stride).enumerate() {
        let start = (y0 as usize + y) * w + x0 as usize;
        for (p, &a) in pixels[start..start+stride].iter_mut().zip(row) {
            if a != 0 {
                *p = byte_pixel(color::over(ink(rgba, f32::from(a) / 255.), *p, 1.));
            }
        }
    }
}

fn shadow_blur(input: &[u8], output: &mut [u8], kernel: &[f32], w: usize, h: usize, vertical: bool) {
    let half = kernel.len() as i32 / 2;
    let (step, len) = if vertical { (w, h) } else { (1, w) };
    for (i, p) in output.iter_mut().enumerate() {
        let coord = ((i / step) % len) as i32;
        let mut sum = 0.;
        let mut weight = 0.;
        // The vertical pass in Blender walks bottom-up.
        let (lo, hi) = ((-half).max(-coord), half.min(len as i32 - 1 - coord));
        for j in lo..=hi {
            let offset = if vertical { lo + hi - j } else { j };
            let k = kernel[(offset + half) as usize];
            sum += f32::from(input[(i as isize + offset as isize * step as isize) as usize]) * k;
            weight += k;
        }
        *p = (sum * weight.recip()) as u8;
    }
}

fn byte_pixel(p: Pixel) -> Pixel {
    let (rgb, alpha) = color::straight(p);
    let alpha = f32::from(color::byte(alpha)) / 255.;
    let [r,g,b] = rgb.map(|v| f32::from(color::byte(v)) * (alpha / 255.));
    [r,g,b,alpha]
}

fn ink(c: Pixel, coverage: f32) -> Pixel {
    let a = c[3] * coverage;
    [c[0] * a, c[1] * a, c[2] * a, a]
}

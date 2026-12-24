use super::*;
use anyhow::{Context as _, ensure};
use ba_edit::vse_text::{Font, Glyph};
use std::collections::HashMap;

pub(super) fn render(
    d: Record<'_>,
    w: usize,
    h: usize,
    ratio: f32,
    blend: &Path,
) -> anyhow::Result<Raster> {
    let flags = d.int("flag");
    let px = d.float("text_size") * ratio;
    let mut out = Raster::filled(w, h, [0.; 4]);
    let raw = d.string("text_ptr");
    if raw.is_empty() || px <= 0. {
        return Ok(out);
    }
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
        (max * w as f32).max(1.0)
    } else {
        f32::INFINITY
    };
    let mut lines = Vec::new();
    for text in raw.split('\n') {
        let mut line = Vec::new();
        let mut advance = 0.0;
        for word in text.split_inclusive(char::is_whitespace) {
            let width = word
                .chars()
                .filter_map(|c| glyphs.get(&c))
                .map(|g| g.advance)
                .sum::<f32>();
            if !line.is_empty() && advance + width > limit {
                lines.push((std::mem::take(&mut line), advance));
                advance = 0.0;
            }
            for ch in word.chars() {
                if let Some(g) = glyphs.get(&ch) {
                    if advance + g.advance > limit && !line.is_empty() && !ch.is_whitespace() {
                        lines.push((std::mem::take(&mut line), advance));
                        advance = 0.;
                    }
                    line.push((ch, advance));
                    advance += g.advance;
                }
            }
        }
        lines.push((line, advance));
    }
    let width = lines.iter().map(|(_, l)| *l).fold(0.0_f32, f32::max);
    let line_height = font.line_height;
    let distance = if flags & 32 != 0 {
        d.float("abs_space_line") * ratio
    } else {
        line_height * d.float("space_line")
    };
    let height = line_height + distance * (lines.len().saturating_sub(1)) as f32;
    let [x, y] = d.floats::<2>("loc");
    let anchor = |n| match n {
        1 => 0.5,
        2 => 1.,
        _ => 0.,
    };
    let x = x * w as f32 - width * anchor(d.int("anchor_x"));
    let y = (1. - y) * h as f32 - height * anchor(d.int("anchor_y"));
    let mut mask = Raster::filled(w, h, [0.; 4]);
    let target = mask.pixels_mut();
    for (j, (line, span)) in lines.iter().enumerate() {
        let ox = (x + (width - span) * anchor(d.int("align"))).round() as i32;
        let baseline = (y + line_height + font.descender).round() as i32
            + (distance * j as f32).round() as i32;
        for &(ch, offset) in line {
            let g = &glyphs[&ch];
            let left = ox
                .saturating_add(offset.round() as i32)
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
                    let v = f32::from(g.coverage[row * g.width + col]) / 255.;
                    let p = &mut target[yy as usize * w + xx as usize][3];
                    *p = v + *p * (1. - v);
                }
            }
        }
    }
    if flags & 2 != 0 {
        let border = d.float("box_margin").max(0.) * w as f32;
        let [l, r, t, b] = [
            x - border,
            x + width + border,
            y - border,
            y + height + border,
        ];
        let radius = d.float("box_roundness").clamp(0., 1.) * (b - t).min(r - l) / 2.;
        let rgba = d.floats::<4>("box_color");
        let dst = out.pixels_mut();
        for yy in (t.floor() as i32).clamp(0, h as i32)..(b.ceil() as i32).clamp(0, h as i32) {
            for xx in (l.floor() as i32).clamp(0, w as i32)..(r.ceil() as i32).clamp(0, w as i32) {
                let (xp, yp) = (xx as f32 + 0.5, yy as f32 + 0.5);
                let dx = (l + radius - xp).max(xp - (r - radius)).max(0.);
                let dy = (t + radius - yp).max(yp - (b - radius)).max(0.);
                let c = (radius + 0.5 - dx.hypot(dy)).clamp(0., 1.);
                dst[yy as usize * w + xx as usize] = ink(rgba, c);
            }
        }
    }
    let outline = if flags & 16 != 0 {
        let grow = (line_height * d.float("outline_width") * 0.5)
            .floor()
            .clamp(0., 32.) as i32;
        if grow != 0 {
            let mut edge = mask.clone();
            let pixels = edge.pixels_mut();
            for (i, p) in pixels.iter_mut().enumerate() {
                let [x, y] = [(i % w) as i32, (i / w) as i32];
                if p[3] >= 1.0 {
                    continue;
                }
                let mut v = p[3];
                for j in -grow..=grow {
                    for k in -grow..=grow {
                        if j * j + k * k <= grow * grow {
                            v = v.max(mask.get(x + k, y + j)[3]);
                        }
                    }
                }
                p[3] = v;
            }
            Some(edge)
        } else {
            None
        }
    } else {
        None
    };
    if flags & 1 != 0 {
        let (sin, cos) = d.float("shadow_angle").sin_cos();
        let shift = line_height * d.float("shadow_offset");
        let [x, y] = [(shift * cos) as i32, (-shift * sin) as i32];
        let shadow = d.floats::<4>("shadow_color");
        let blur = line_height * d.float("shadow_blur") * 0.5;
        let source = outline.as_ref().unwrap_or(&mask);
        let blurred = if blur > 0.0 {
            Some(color::blur(source.clone(), blur, blur))
        } else {
            None
        };
        let source = blurred.as_ref().unwrap_or(source);
        for (i, p) in out.pixels_mut().iter_mut().enumerate() {
            let coverage = source.get((i % w) as i32 - x, (i / w) as i32 - y)[3];
            *p = color::over(*p, ink(shadow, coverage), 1.);
        }
    }
    if let Some(outline) = outline {
        let rgba = d.floats::<4>("outline_color");
        for (p, m) in out.pixels_mut().iter_mut().zip(outline.pixels.iter()) {
            *p = color::over(*p, ink(rgba, m[3]), 1.);
        }
    }
    let rgba = d.floats::<4>("color");
    for (p, m) in out.pixels_mut().iter_mut().zip(mask.pixels.iter()) {
        *p = color::over(*p, ink(rgba, m[3]), 1.);
    }
    Ok(out)
}

fn ink(c: Pixel, coverage: f32) -> Pixel {
    let a = c[3] * coverage;
    [c[0] * a, c[1] * a, c[2] * a, a]
}

//! Blender's GPL built-in Bfont (`release/datafiles/bfont.pfb`) as the points
//! FreeType reads from it, in font units. `bfont.bin` holds, per code point of
//! the font's Unicode map: code point (u32), advance (i16), contour count (u8)
//! and each contour's point count (u16) and points (i16 x, i16 y, tag).

use super::glyph::{PointTag, RawPoint, to_bezier};
use std::collections::HashMap;
use std::sync::OnceLock;

/// `BLF_VFONT_METRICS_SCALE_DEFAULT`: Bfont has no font bounding box.
pub(super) const SCALE: f32 = (1.0f64 / 1000.0) as f32;
pub(super) const UNITS_PER_EM: i64 = 1000;
pub(super) const ASCENT: f32 = 0.8;
pub(super) const EM: f32 = 1.0;

#[derive(Clone, Copy)]
pub(super) struct Point {
    pub hl: [f32; 2],
    pub co: [f32; 2],
    pub hr: [f32; 2],
    pub vl: bool,
    pub vr: bool,
}

pub(super) struct Spline {
    pub points: Vec<Point>,
}

pub(super) struct Glyph {
    pub advance: f32,
    pub splines: Vec<Spline>,
}

pub(super) struct Raw {
    pub advance: i16,
    pub contours: Vec<Vec<RawPoint>>,
}

fn glyphs() -> &'static HashMap<u32, (Raw, OnceLock<Glyph>)> {
    static GLYPHS: OnceLock<HashMap<u32, (Raw, OnceLock<Glyph>)>> = OnceLock::new();
    GLYPHS.get_or_init(|| {
        let mut bytes = &include_bytes!("bfont.bin")[..];
        let mut read = |size: usize| {
            let (prefix, tail) = bytes.split_at(size);
            bytes = tail;
            prefix
        };
        let count = u16::from_le_bytes(read(2).try_into().unwrap());
        (0..count)
            .map(|_| {
                let code = u32::from_le_bytes(read(4).try_into().unwrap());
                let advance = i16::from_le_bytes(read(2).try_into().unwrap());
                let contours = (0..read(1)[0])
                    .map(|_| {
                        let len = u16::from_le_bytes(read(2).try_into().unwrap());
                        (0..len)
                            .map(|_| {
                                let p = read(5);
                                let x = i16::from_le_bytes([p[0], p[1]]);
                                let y = i16::from_le_bytes([p[2], p[3]]);
                                let tag = if p[4] == 1 { PointTag::Cubic } else { PointTag::On };
                                ([f32::from(x), f32::from(y)], tag)
                            })
                            .collect()
                    })
                    .collect();
                (code, (Raw { advance, contours }, OnceLock::new()))
            })
            .collect()
    })
}

pub(super) fn raw(codepoint: u32) -> Option<&'static Raw> {
    glyphs().get(&codepoint).map(|g| &g.0)
}

/// The glyph's Bézier splines at font size 1.
pub(super) fn glyph(codepoint: u32) -> Option<&'static Glyph> {
    let (raw, made) = glyphs().get(&codepoint)?;
    Some(made.get_or_init(|| Glyph {
        advance: f32::from(raw.advance) * SCALE,
        splines: raw
            .contours
            .iter()
            .map(|c| Spline {
                points: to_bezier(c, SCALE)
                    .into_iter()
                    .map(|b| Point {
                        hl: [b.vec[0][0], b.vec[0][1]],
                        co: [b.vec[1][0], b.vec[1][1]],
                        hr: [b.vec[2][0], b.vec[2][1]],
                        vl: b.h1 == 2,
                        vr: b.h2 == 2,
                    })
                    .collect(),
            })
            .collect(),
    }))
}

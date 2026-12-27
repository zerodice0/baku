//! Cyclic outlines of Blender's built-in Bfont glyphs, sampled at the default
//! resolution (used to instance glyphs from geometry nodes).

use super::builtin::{self, Point, Spline};

const HD_VECT: bool = true;

fn forward_diff(q0: f32, q1: f32, q2: f32, q3: f32, it: usize, out: &mut Vec<f32>) {
    let mut f = it as f32;
    let rt0 = q0;
    let rt1 = 3.0 * (q1 - q0) / f;
    f *= f;
    let rt2 = 3.0 * (q0 - 2.0 * q1 + q2) / f;
    f *= it as f32;
    let rt3 = (q3 - q0 + 3.0 * (q1 - q2)) / f;
    let mut c0 = rt0;
    let mut c1 = rt1 + rt2 + rt3;
    let mut c2 = 2.0 * rt2 + 6.0 * rt3;
    let c3 = 6.0 * rt3;
    for _ in 0..it {
        out.push(c0);
        c0 += c1;
        c1 += c2;
        c2 += c3;
    }
}

fn sample_curve(
    spline: &Spline,
    resolu: usize,
    off_x: f32,
    off_y: f32,
    size: f32,
    out: &mut Vec<[f32; 2]>,
) -> Option<()> {
    let pts = &spline.points;
    let n = pts.len();
    if n < 2 {
        return None;
    }
    let tf = |p: Point| -> ([f32; 2], [f32; 2], [f32; 2]) {
        (
            [(p.co[0] + off_x) * size, (p.co[1] + off_y) * size],
            [(p.hr[0] + off_x) * size, (p.hr[1] + off_y) * size],
            [(p.hl[0] + off_x) * size, (p.hl[1] + off_y) * size],
        )
    };
    let co: Vec<[f32; 2]> = (0..n).map(|i| tf(pts[i]).0).collect();
    let hr: Vec<[f32; 2]> = (0..n).map(|i| tf(pts[i]).1).collect();
    let hl: Vec<[f32; 2]> = (0..n).map(|i| tf(pts[i]).2).collect();
    let mut tmp_x = Vec::new();
    tmp_x.try_reserve_exact(resolu).ok()?;
    let mut tmp_y = Vec::new();
    tmp_y.try_reserve_exact(resolu).ok()?;
    let mut push_bez = |a0: [f32; 2],
                        a1: [f32; 2],
                        a2: [f32; 2],
                        a3: [f32; 2],
                        out: &mut Vec<[f32; 2]>|
     -> Option<()> {
        tmp_x.clear();
        tmp_y.clear();
        forward_diff(a0[0], a1[0], a2[0], a3[0], resolu, &mut tmp_x);
        forward_diff(a0[1], a1[1], a2[1], a3[1], resolu, &mut tmp_y);
        for i in 0..resolu {
            out.push([tmp_x[i], tmp_y[i]]);
        }
        Some(())
    };
    // BKE_curve_bevelList_make() samples cyclic Beziers starting with the
    // closing segment (last -> first), then each segment in order.
    let mut prev = n - 1;
    let mut cur = 0usize;
    for _ in 0..n {
        if pts[prev].vr == HD_VECT && pts[cur].vl == HD_VECT {
            out.push(co[prev]);
        } else {
            push_bez(co[prev], hr[prev], hl[cur], co[cur], out)?;
        }
        prev = cur;
        cur += 1;
        if cur >= n {
            cur = 0;
        }
    }
    Some(())
}

/// Evaluated cyclic Bfont outlines in control-point order, in font units.
pub fn builtin_glyph_outline(ch: char) -> Option<(f32, Vec<Vec<[f32; 2]>>)> {
    const RESOLUTION: usize = 12;
    let glyph = builtin::glyph(ch as u32)?;
    let mut contours = Vec::with_capacity(glyph.splines.len());
    for spline in &glyph.splines {
        let first = spline.points.first()?;
        let last = spline.points.last()?;
        let mut points = Vec::new();
        sample_curve(spline, RESOLUTION, 0.0, 0.0, 1.0, &mut points)?;
        points.rotate_left(if last.vr && first.vl { 1 } else { RESOLUTION });
        contours.push(points);
    }
    Some((glyph.advance, contours))
}


//! Sequencer adapter for the shared mask rasterizer.
use super::{Raster, Record};
use super::super::mask_raster;

type V2 = [f32; 2];

/// The image modifier runs before crop, transform and output flip. Sample its
/// screen-space mask at the forward mapping of each source pixel center.
pub(super) fn for_strip(
    raster: Raster,
    [w, h]: [usize; 2],
    scale: V2,
    offset: V2,
    angle: f32,
    origin: V2,
    proxy: f32,
) -> Raster {
    let identity = raster.w == w
        && raster.h == h
        && scale == [1.; 2]
        && offset == [0.; 2]
        && angle == 0.
        && proxy == 1.;
    let float = raster.float;
    let straight = |p| {
        if float {
            return p;
        }
        let ([r, g, b], a) = super::color::straight(p);
        [r, g, b, a]
    };
    if identity {
        return if float {
            raster
        } else {
            raster.map(|p| *p = straight(*p))
        };
    }
    let (sin, cos) = angle.sin_cos();
    let center = [w as f32 / 2., h as f32 / 2.];
    let canvas = [
        center[0] + ((raster.w as i64 - w as i64) / 2) as f32,
        center[1] + ((raster.h as i64 - h as i64) / 2) as f32,
    ];
    let pivot: V2 = std::array::from_fn(|i| (origin[i] - 0.5) * center[i] * 2. * proxy);
    let mut out = Raster::filled(w, h, [0.; 4]);
    out.float = raster.float;
    let height = raster.h as f32;
    for (i, p) in out.pixels_mut().iter_mut().enumerate() {
        let x = ((i % w) as f32 + 0.5 - center[0]) * proxy - pivot[0];
        let y = (h as f32 - (i / w) as f32 - 0.5 - center[1]) * proxy - pivot[1];
        let u = cos * x * scale[0] - sin * y * scale[1] + canvas[0] + offset[0] + pivot[0] - 0.5;
        let v = height
            - (sin * x * scale[0] + cos * y * scale[1] + canvas[1] + offset[1] + pivot[1])
            - 0.5;
        if !(u > -1.0 && u < raster.w as f32 && v > -1.0 && v < height) {
            continue;
        }
        let [a, b] = [u.floor() as i32, v.floor() as i32];
        let [fx, fy] = [u - a as f32, v - b as f32];
        let [p0, p1, p2, p3] = [
            raster.get(a, b),
            raster.get(a + 1, b),
            raster.get(a, b + 1),
            raster.get(a + 1, b + 1),
        ]
        .map(straight);
        *p = std::array::from_fn(|c| mix(mix(p0[c], p1[c], fx), mix(p2[c], p3[c], fx), fy));
        if !raster.float {
            *p = p.map(|d| f32::from(super::color::byte(d)) / 255.);
        }
    }
    out
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub(super) fn render(mask: Record<'_>, w: usize, h: usize, frame: f32, float: bool) -> Raster {
    let mut coverage = vec![0.; w * h];
    let frame = frame + mask.int("sfra") as f32;
    mask_raster::Rasterizer::new([w, h]).accumulate(&mask_raster::Mask::new(mask, frame), frame, true, 1., &mut coverage);
    let pixels = coverage.into_iter().map(|v| {
        let m = if float { v } else { (v * 255.).floor() / 255. };
        [m, m, m, 1.]
    }).collect();
    Raster::from_pixels(w, h, pixels, float)
}

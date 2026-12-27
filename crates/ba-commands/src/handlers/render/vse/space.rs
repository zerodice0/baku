//! Blender's SDR working spaces, with linear Rec.709 as the renderer interchange.
use super::{Pixel, Raster, Record, color};
use rayon::prelude::*;

type Matrix = [[f32; 3]; 3];
const XYZ_TO_709: Matrix = [
    [3.240_97, -1.537_383_2, -0.498_610_8],
    [-0.969_243_6, 1.875_967_5, 0.041_555_1],
    [0.055_630_1, -0.203_977, 1.056_971_5],
];
const XYZ_TO_P3: Matrix = [
    [2.493_497, -0.931_383_6, -0.402_710_8],
    [-0.829_489, 1.762_664_1, 0.023_624_7],
    [0.035_845_8, -0.076_172_4, 0.956_884_5],
];
const XYZ_TO_2020: Matrix = [
    [1.716_651_2, -0.355_670_8, -0.253_366_3],
    [-0.666_684_4, 1.616_481_2, 0.015_768_5],
    [0.017_639_9, -0.042_770_6, 0.942_103_1],
];
const XYZ: Matrix = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Linear,
    Srgb,
    Gamma(f32),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Space {
    xyz_to_rgb: Matrix,
    transfer: Transfer,
}

impl Space {
    pub(super) const LINEAR: Self = Self {
        xyz_to_rgb: XYZ_TO_709,
        transfer: Transfer::Linear,
    };
    pub(super) const SRGB: Self = Self {
        xyz_to_rgb: XYZ_TO_709,
        transfer: Transfer::Srgb,
    };

    pub(super) fn by_name(name: &str) -> Option<Self> {
        use Transfer::*;
        let (xyz_to_rgb, transfer) = match name {
            "sRGB" | "srgb_rec709_display" | "srgb_rec709_scene" | "sRGB I-D65" => {
                return Some(Self::SRGB);
            }
            "Linear" | "Linear Rec.709" | "lin_rec709_scene" | "Linear Rec.709 (sRGB)" => {
                return Some(Self::LINEAR);
            }
            "Linear CIE-XYZ D65" | "Linear CIE-XYZ I-D65" | "lin_ciexyzd65_scene" => (XYZ, Linear),
            "Linear DCI-P3 D65" | "Linear DCI-P3 I-D65" | "lin_p3d65_scene" => (XYZ_TO_P3, Linear),
            "Linear Rec.2020" | "Linear BT.2020" | "lin_rec2020_scene" => (XYZ_TO_2020, Linear),
            "Display P3" | "Display P3 I-D65" | "srgb_p3d65_display" => (XYZ_TO_P3, Srgb),
            "Rec.1886" | "BT.1886" | "g24_rec709_display" => (XYZ_TO_709, Gamma(2.4)),
            "Rec.709-A" | "blender:g1961_rec709_display" => (XYZ_TO_709, Gamma(1.961)),
            "Rec.2020" | "BT.2020" | "g24_rec2020_display" => (XYZ_TO_2020, Gamma(2.4)),
            _ => return None,
        };
        Some(Self {
            xyz_to_rgb,
            transfer,
        })
    }

    pub(super) fn scene(scene: Record<'_>) -> Self {
        let name = scene.string("sequencer_colorspace_settings.name");
        Self::by_name(name).unwrap_or(Self::SRGB)
    }

    pub(super) fn convert(self, mut raster: Raster, target: Self) -> Raster {
        if self == target {
            return raster;
        }
        let processor = self.processor(target);
        if raster.solid.is_some() {
            raster = raster.map(|p| *p = processor(*p));
        } else {
            // Constant sections in an otherwise transformed image share an
            // exact color transform, including its transfer function.
            let apply = |row: &mut [Pixel]| {
                let mut last = None;
                for p in row {
                    let (source, target) = match last {
                        Some((source, target)) if source == *p => (source, target),
                        _ => (*p, processor(*p)),
                    };
                    *p = target;
                    last = Some((source, target));
                }
            };
            let pixels = raster.pixels_mut();
            if pixels.len() >= 256 * 256 {
                pixels.par_chunks_mut(8192).for_each(apply);
            } else {
                apply(pixels);
            }
        }
        raster.float = true;
        raster
    }

    pub(super) fn processor(self, target: Self) -> impl Fn(Pixel) -> Pixel {
        let rgb = self.rgb_processor(target);
        move |p| {
            if self == target {
                return p;
            }
            let (color, a) = color::straight(p);
            let [r, g, b] = rgb(color).map(|v| v * if a > 0. { a } else { 1. });
            [r, g, b, a]
        }
    }

    pub(super) fn rgb_processor(self, target: Self) -> impl Fn([f32; 3]) -> [f32; 3] {
        let matrix = (self.xyz_to_rgb != target.xyz_to_rgb)
            .then(|| multiply(target.xyz_to_rgb, inverse(self.xyz_to_rgb)));
        move |rgb| {
            if self == target {
                return rgb;
            }
            let rgb = rgb.map(|x| self.transfer.decode(x));
            let rgb = matrix.map_or(rgb, |m| m.map(|row| dot(row, rgb)));
            rgb.map(|v| target.transfer.encode(v))
        }
    }
}

impl Transfer {
    fn decode(self, x: f32) -> f32 {
        match self {
            Self::Linear => x,
            Self::Srgb => color::decode(x),
            Self::Gamma(g) => x.max(0.).powf(g),
        }
    }
    fn encode(self, x: f32) -> f32 {
        match self {
            Self::Linear => x,
            Self::Srgb => color::encode(x),
            Self::Gamma(g) => x.max(0.).powf(g.recip()),
        }
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0].mul_add(b[0], a[1].mul_add(b[1], a[2] * b[2]))
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[(i + 1) % 3] * b[(i + 2) % 3] - a[(i + 2) % 3] * b[(i + 1) % 3])
}
fn inverse([a, b, c]: Matrix) -> Matrix {
    let cols = [cross(b, c), cross(c, a), cross(a, b)];
    let d = dot(a, cols[0]).recip();
    std::array::from_fn(|i| std::array::from_fn(|j| cols[j][i] * d))
}
fn multiply(a: Matrix, b: Matrix) -> Matrix {
    a.map(|row| std::array::from_fn(|j| dot(row, b.map(|col| col[j]))))
}

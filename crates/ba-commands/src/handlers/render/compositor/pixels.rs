use std::sync::Arc;

use ba_blend::Value as Record;
use ba_protocol::CommandError;
use rayon::prelude::*;

use super::invalid;

pub type Pixel = [f32; 4];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Shape {
    pub w: usize,
    pub h: usize,
}

impl Shape {
    pub fn new(w: u32, h: u32) -> Result<Self, CommandError> {
        let (w, h) = (w as usize, h as usize);
        if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| n > 67_108_864) {
            return Err(invalid(format!(
                "invalid compositor image dimensions {w}x{h}"
            )));
        }
        Ok(Self { w, h })
    }

    pub fn len(self) -> usize {
        self.w * self.h
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sampling {
    /// Blender's bottom-up image-domain transform.
    pub forward: [[f32; 3]; 2],
    /// Inverse mapping in the same coordinate system, cached for pixel sampling.
    pub inverse: [[f32; 3]; 2],
    pub interpolation: i32,
    pub extension: [i32; 2],
}

impl Sampling {
    fn then(self, mut next: Self) -> Self {
        fn compose(a: [[f32; 3]; 2], b: [[f32; 3]; 2]) -> [[f32; 3]; 2] {
            std::array::from_fn(|i| {
                std::array::from_fn(|j| {
                    a[i][0] * b[0][j] + a[i][1] * b[1][j] + if j == 2 { a[i][2] } else { 0. }
                })
            })
        }
        next.forward = compose(next.forward, self.forward);
        next.inverse = compose(self.inverse, next.inverse);
        next
    }
}

#[derive(Clone, Copy)]
pub(super) enum ImageDomainOutput {
    Uniform,
    Normalized,
    Pixel,
    Dimensions,
    Resolution,
    Location,
    Rotation,
    Scale,
}

#[derive(Clone)]
pub(super) enum Data<'a> {
    Constant(Pixel),
    Borrowed(Shape, &'a [Pixel]),
    Owned(Shape, Arc<Vec<Pixel>>),
    Transformed(Shape, Arc<Data<'a>>, Sampling),
}

impl<'a> Data<'a> {
    pub fn owned(shape: Shape, pixels: Vec<Pixel>) -> Self {
        Self::Owned(shape, Arc::new(pixels))
    }

    pub fn shape(&self) -> Option<Shape> {
        match self {
            Self::Constant(_) => None,
            Self::Borrowed(shape, _) | Self::Owned(shape, _) | Self::Transformed(shape, ..) => {
                Some(*shape)
            }
        }
    }

    pub fn scalar(&self, name: &str) -> Result<f32, String> {
        Ok(self.constant(name)?[0])
    }

    pub fn constant(&self, name: &str) -> Result<Pixel, String> {
        match self {
            Self::Constant(p) => Ok(*p),
            _ => Err(format!("{name} must be a single value, not an image")),
        }
    }

    pub fn pixel(&self, domain: Shape, x: usize, y: usize) -> Pixel {
        match self {
            Self::Constant(c) => *c,
            Self::Borrowed(shape, pixels) => Self::sample_centered(*shape, pixels, domain, x, y),
            Self::Owned(shape, pixels) => Self::sample_centered(*shape, pixels, domain, x, y),
            Self::Transformed(_, source, sampling) => {
                let (shape, pixels) = source.plane().expect("transform source plane");
                let x = x as f32 - (domain.w as f32 - 1.) * 0.5;
                let y = (domain.h as f32 - 1.) * 0.5 - y as f32;
                let [[xx, xy, dx], [yx, yy, dy]] = sampling.inverse;
                let u = xx * x + xy * y + dx + (shape.w as f32 - 1.) * 0.5;
                let v = (shape.h as f32 - 1.) * 0.5 - (yx * x + yy * y + dy);
                sample(
                    pixels,
                    shape,
                    u,
                    v,
                    sampling.interpolation,
                    sampling.extension,
                )
            }
        }
    }

    fn sample_centered(shape: Shape, pixels: &[Pixel], domain: Shape, x: usize, y: usize) -> Pixel {
        if shape == domain {
            return pixels[y * shape.w + x];
        }
        let x = x as f32 + (shape.w as f32 - domain.w as f32) * 0.5;
        let y = y as f32 + (shape.h as f32 - domain.h as f32) * 0.5;
        sample(pixels, shape, x, y, 1, [0, 0])
    }

    pub fn plane(&self) -> Option<(Shape, &[Pixel])> {
        match self {
            Self::Constant(_) | Self::Transformed(..) => None,
            Self::Borrowed(shape, p) => Some((*shape, p)),
            Self::Owned(shape, p) => Some((*shape, p)),
        }
    }

    pub fn realized(&self) -> Self {
        if let Self::Transformed(shape, ..) = self {
            Self::owned(
                *shape,
                frame_pixels(*shape, |x, y| self.pixel(*shape, x, y)),
            )
        } else {
            self.clone()
        }
    }

    pub fn transformed(&self, shape: Shape, sampling: Sampling) -> Self {
        if let Self::Transformed(_, source, prev) = self {
            Self::Transformed(shape, Arc::clone(source), prev.then(sampling))
        } else {
            Self::Transformed(shape, Arc::new(self.clone()), sampling)
        }
    }

    /// Socket conversions act on pixels before the compositor realizes their domain.
    pub fn map_domain(self, f: impl Fn(Pixel) -> Pixel + Sync) -> Self {
        match self {
            Self::Transformed(shape, source, sampling) => Self::Transformed(
                shape,
                Arc::new(Arc::unwrap_or_clone(source).map(f)),
                sampling,
            ),
            data => data.map(f),
        }
    }

    pub fn image_domain(&self, output: ImageDomainOutput) -> Self {
        use ImageDomainOutput::*;
        let Some(shape) = self.shape() else {
            return Self::Constant([0.; 4]);
        };
        let (resolution, transform) = match self {
            Self::Transformed(_, source, sampling) => (
                source.shape().expect("transform source plane"),
                Some(*sampling),
            ),
            _ => (shape, None),
        };
        let [w, h] = [resolution.w as f32, resolution.h as f32];
        let vector = |x, y| Self::Constant([x, y, 0., 0.]);
        let forward = || transform.map_or([[1., 0., 0.], [0., 1., 0.]], |s| s.forward);
        match output {
            Resolution => vector(w, h),
            Dimensions => {
                let [[a, b, _], [c, d, _]] = forward();
                if (a - 1.).abs().max((d - 1.).abs()).max(b.abs()).max(c.abs()) < 1e-5 {
                    vector(w, h)
                } else {
                    // Transform the four edge corners about the display center.
                    // Keep the operation order of Blender's float bounds calculation.
                    let extent = |x: f32, y: f32| {
                        let shift = x * (-w / 2.) + y * (-h / 2.);
                        let points = [shift, x * w + shift, y * h + shift, x * w + y * h + shift];
                        let low = points.into_iter().fold(f32::INFINITY, f32::min);
                        let high = points.into_iter().fold(f32::NEG_INFINITY, f32::max);
                        (high.ceil() - low.floor()).max(1.)
                    };
                    vector(extent(a, b), extent(c, d))
                }
            }
            Location => {
                let [[_, _, x], [_, _, y]] = forward();
                vector(x, y)
            }
            Rotation => {
                let [[a, ..], [c, ..]] = forward();
                Self::Constant(scalar(c.atan2(a)))
            }
            Scale => {
                let [[a, b, _], [c, d, _]] = forward();
                vector(a.hypot(c), b.hypot(d))
            }
            Uniform | Normalized | Pixel => {
                let coords = frame_pixels(resolution, |x, y| {
                    let (x, y) = (x as f32, (resolution.h - 1 - y) as f32);
                    let (x, y) = match output {
                        Uniform => ((2. * x + 1. - w) / w.max(h), (2. * y + 1. - h) / w.max(h)),
                        Normalized => ((x + 0.5) / w, (y + 0.5) / h),
                        Pixel => (x, y),
                        _ => unreachable!(),
                    };
                    [x, y, 0., 0.]
                });
                let data = Self::owned(resolution, coords);
                if let Some(sampling) = transform {
                    data.transformed(shape, sampling)
                } else {
                    data
                }
            }
        }
    }

    pub fn map(self, f: impl Fn(Pixel) -> Pixel + Sync) -> Self {
        match self {
            Self::Constant(p) => Self::Constant(f(p)),
            Self::Borrowed(shape, pixels) => {
                Self::owned(shape, pixels.iter().copied().map(f).collect())
            }
            Self::Transformed(shape, ..) => Self::owned(
                shape,
                frame_pixels(shape, |x, y| f(self.pixel(shape, x, y))),
            ),
            Self::Owned(shape, mut pixels) => {
                if let Some(data) = Arc::get_mut(&mut pixels) {
                    data.iter_mut().for_each(|p| *p = f(*p));
                    Self::Owned(shape, pixels)
                } else {
                    Self::owned(shape, pixels.iter().copied().map(f).collect())
                }
            }
        }
    }

    pub fn into_frame(self, frame: Shape) -> Vec<Pixel> {
        match self {
            Self::Constant(c) => vec![c; frame.len()],
            Self::Owned(shape, data) if shape == frame => Arc::unwrap_or_clone(data),
            Self::Borrowed(shape, data) if shape == frame => data.to_vec(),
            _ => frame_pixels(frame, |x, y| self.pixel(frame, x, y)),
        }
    }
}

pub(super) fn frame_pixels(shape: Shape, f: impl Fn(usize, usize) -> Pixel + Sync) -> Vec<Pixel> {
    if shape.len() >= 65_536 {
        return (0..shape.len())
            .into_par_iter()
            .map(|i| f(i % shape.w, i / shape.w))
            .collect();
    }
    let mut out = Vec::with_capacity(shape.len());
    for y in 0..shape.h {
        for x in 0..shape.w {
            out.push(f(x, y));
        }
    }
    out
}

pub(super) fn sample(
    p: &[Pixel],
    size: Shape,
    x: f32,
    y: f32,
    interp: i32,
    extend: [i32; 2],
) -> Pixel {
    let idx = |v: i64, n: usize, mode| -> Option<usize> {
        let n = n as i64;
        match mode {
            1 => Some(v.clamp(0, n - 1) as usize),
            2 => Some(v.rem_euclid(n) as usize),
            _ => (0..n).contains(&v).then_some(v as usize),
        }
    };
    let get = |x: i64, y: i64| {
        idx(x, size.w, extend[0])
            .zip(idx(y, size.h, extend[1]))
            .map_or([0.; 4], |(x, y)| p[y * size.w + x])
    };
    if interp == 0 {
        return get(x.round() as i64, y.round() as i64);
    }
    let (ix, iy) = (x.floor() as i64, y.floor() as i64);
    let (u, v) = (x - ix as f32, y - iy as f32);
    if interp == 2 {
        // Cubic B-spline, as used by Blender's bicubic compositor sampler.
        let weights = |t: f32| {
            let p = (1. - t).powi(3);
            let q = t.powi(3);
            [
                p / 6.,
                (4. + 3. * t * t * (t - 2.)) / 6.,
                (4. + 3. * (1. - t).powi(2) * (-1. - t)) / 6.,
                q / 6.,
            ]
        };
        let (wx, wy) = (weights(u), weights(v));
        let mut color = [0.; 4];
        for (j, wy) in wy.into_iter().enumerate() {
            for (i, wx) in wx.into_iter().enumerate() {
                accum(
                    &mut color,
                    get(ix + i as i64 - 1, iy + j as i64 - 1),
                    wx * wy,
                );
            }
        }
        return color;
    }
    let a = lerp4(get(ix, iy), get(ix + 1, iy), u);
    let b = lerp4(get(ix, iy + 1), get(ix + 1, iy + 1), u);
    lerp4(a, b, v)
}

pub(super) fn accum(to: &mut Pixel, v: Pixel, w: f32) {
    for i in 0..4 {
        to[i] += v[i] * w;
    }
}

pub(super) fn lerp(a: f32, b: f32, w: f32) -> f32 {
    a * (1. - w) + b * w
}

pub(super) fn lerp4(a: Pixel, b: Pixel, w: f32) -> Pixel {
    std::array::from_fn(|i| lerp(a[i], b[i], w))
}

pub(super) fn srgb_to_linear(v: f32) -> f32 {
    if v < 0.04045 {
        v.max(0.) / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn rgb_map(mut p: Pixel, f: impl Fn(f32) -> f32) -> Pixel {
    p[..3].iter_mut().for_each(|v| *v = f(*v));
    p
}

pub(super) fn scalar(v: f32) -> Pixel {
    [v, 0., 0., 0.]
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ValueType {
    Float,
    Color,
    Vector2,
    Vector,
    Vector4,
    Menu,
}

impl ValueType {
    pub fn from_socket(s: Record<'_>) -> Self {
        match s.int("type") {
            1 => match s.follow("default_value").map(|v| v.int("dimensions")) {
                Some(2) => Self::Vector2,
                Some(4) => Self::Vector4,
                _ => Self::Vector,
            },
            2 => Self::Color,
            15 => Self::Menu,
            24 => match s.follow("default_value").map(|v| v.int("dimensions")) {
                Some(2) => Self::Vector2,
                _ => Self::Vector,
            },
            _ => Self::Float,
        }
    }

    pub fn default_value(self, socket: Record<'_>) -> Pixel {
        let Some(d) = socket.follow("default_value") else {
            return [0.; 4];
        };
        match self {
            Self::Float if matches!(socket.int("type"), 4 | 6) => scalar(d.int("value") as f32),
            Self::Float => scalar(d.float("value")),
            Self::Menu => scalar(d.int("value") as f32),
            Self::Color | Self::Vector4 => d.floats::<4>("value"),
            Self::Vector2 | Self::Vector if socket.int("type") == 24 => {
                let v = d.field("value");
                std::array::from_fn(|i| {
                    if i < 3 {
                        v.and_then(|f| f.at(i)).map_or(0., |v| v.int("") as f32)
                    } else {
                        0.
                    }
                })
            }
            Self::Vector2 | Self::Vector => {
                let [x, y, z] = d.floats::<3>("value");
                [x, y, z, 0.]
            }
        }
    }

    pub fn convert(self, to: Self, p: Pixel) -> Pixel {
        if self == to {
            return p;
        }
        let f = || match self {
            Self::Color => p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722,
            Self::Vector2 => (p[0] + p[1]) * 0.5,
            Self::Vector => (p[0] + p[1] + p[2]) / 3.,
            Self::Vector4 => (p[0] + p[1] + p[2] + p[3]) * 0.25,
            _ => p[0],
        };
        match (self, to) {
            (_, Self::Float | Self::Menu) => scalar(f()),
            (Self::Vector2 | Self::Vector, Self::Color) => [p[0], p[1], p[2], 1.],
            (Self::Vector4, Self::Color) | (Self::Color, Self::Vector4) => p,
            (Self::Float | Self::Menu, Self::Color) => [p[0], p[0], p[0], 1.],
            (Self::Float | Self::Menu, _) => [p[0], p[0], p[0], 0.],
            (_, Self::Vector2) => [p[0], p[1], 0., 0.],
            _ => [p[0], p[1], p[2], 0.],
        }
    }
}

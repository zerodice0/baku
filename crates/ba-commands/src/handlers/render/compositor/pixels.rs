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
        if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| n > isize::MAX as usize / size_of::<Pixel>()) {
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
    pub gpu_filter: Option<GpuFootprint>,
}

#[derive(Clone, Copy)]
pub(super) struct GpuFootprint {
    count: usize,
    spacing: [f32; 2],
}

impl GpuFootprint {
    pub fn new([[xx, xy, _], [yx, yy, _]]: [[f32; 3]; 2]) -> Self {
        let (a, b, c) = (xx * xx + xy * xy, xx * yx + xy * yy, yx * yx + yy * yy);
        let major = ((a + c + (a - c).hypot(2. * b)) * 0.5).sqrt();
        let minor = ((xx * yy - xy * yx).abs() / major).max(1.);
        let ratio = major / minor;
        // An isotropic footprint samples only the base level's bilinear texel.
        // Otherwise distribute bilinear taps along the principal texture axis.
        let count = if ratio < 1.0001 { 1 } else { (ratio.ceil() as usize).min(16) };
        let angle = (2. * b).atan2(a - c) * 0.5;
        let (sin, cos) = angle.sin_cos();
        Self { count, spacing: [cos * minor * 0.5, -sin * minor * 0.5] }
    }

    fn sample(self, plane: &[Pixel], shape: Shape, u: f32, v: f32, extension: [i32; 2]) -> Pixel {
        if self.count == 1 { return sample(plane, shape, u, v, 1, extension); }
        let mut color = [0.; 4];
        for i in 0..self.count {
            let t = (i as f32 + 0.5) - self.count as f32 * 0.5;
            let [x, y] = self.spacing;
            let tap = sample(plane, shape, u + t * x, v + t * y, 1, extension);
            for j in 0..4 { color[j] += tap[j]; }
        }
        color.map(|x| x / self.count as f32)
    }
}

impl Sampling {
    fn matches_origin(self, [x, y]: [f32; 2]) -> bool {
        self.inverse == [[1., 0., -x], [0., 1., -y]]
    }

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
        if next.gpu_filter.is_some() { next.gpu_filter = Some(GpuFootprint::new(next.inverse)); }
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

fn transformed_dimensions(shape: Shape, [[a, b, _], [c, d, _]]: [[f32; 3]; 2]) -> [f32; 2] {
    let [w, h] = [shape.w as f32, shape.h as f32];
    if (a - 1.).abs().max((d - 1.).abs()).max(b.abs()).max(c.abs()) < 1e-5 {
        return [w, h];
    }
    // Blender floors/ceils opposite bounds independently in centered compositor space.
    let extent = |x: f32, y: f32| {
        let shift = x * (-w / 2.) + y * (-h / 2.);
        let points = [shift, x * w + shift, y * h + shift, x * w + y * h + shift];
        let low = points.into_iter().fold(f32::INFINITY, f32::min);
        let high = points.into_iter().fold(f32::NEG_INFINITY, f32::max);
        (high.ceil() - low.floor()).max(1.)
    };
    [extent(a, b), extent(c, d)]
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
        self.pixel_in_domain(domain, [0.; 2], x, y)
    }

    pub fn pixel_in_domain(&self, domain: Shape, translation: [f32; 2], x: usize, y: usize) -> Pixel {
        self.sampler_in_domain(domain, translation)(x, y)
    }

    pub fn sampler_in_domain(&self, domain: Shape, translation: [f32; 2]) -> impl Fn(usize, usize) -> Pixel + Sync + '_ {
        self.typed_sampler_in_domain(domain, translation, true)
    }

    pub fn typed_sampler_in_domain(
        &self, domain: Shape, translation: [f32; 2], rgba: bool,
    ) -> impl Fn(usize, usize) -> Pixel + Sync + '_ {
        let bilinear = match self {
            Self::Transformed(_, source, sampling) if sampling.interpolation == 1 => {
                let (shape, pixels) = source.plane().expect("transform source plane");
                if shape == domain && sampling.matches_origin(translation) {
                    None
                } else {
                    Some((shape, pixels, sampling.extension, normalized_sampler(*sampling, shape, domain, translation)))
                }
            }
            _ => None,
        };
        move |x, y| {
            if let Some((shape, pixels, extension, [[xx, xy, tx], [yx, yy, ty]])) = bilinear {
                let x = x as f32;
                let y = (domain.h - 1 - y) as f32;
                let u = (xx * x + xy * y + tx) * shape.w as f32 - 0.5;
                let v = (yx * x + yy * y + ty) * shape.h as f32 - 0.5;
                sample_bilinear_bottom_up(pixels, shape, u, v, extension, rgba)
            } else {
                self.sample_in_domain(domain, translation, x, y)
            }
        }
    }

    fn sample_in_domain(&self, domain: Shape, translation: [f32; 2], x: usize, y: usize) -> Pixel {
        match self {
            Self::Constant(c) => *c,
            Self::Borrowed(shape, pixels) => Self::sample_centered(*shape, pixels, domain, translation, x, y),
            Self::Owned(shape, pixels) => Self::sample_centered(*shape, pixels, domain, translation, x, y),
            Self::Transformed(_, source, sampling) => {
                let (shape, pixels) = source.plane().expect("transform source plane");
                if shape == domain && sampling.matches_origin(translation) {
                    return pixels[y * shape.w + x];
                }
                let x = x as f32 - (domain.w as f32 - 1.) * 0.5 + translation[0];
                let y = (domain.h as f32 - 1.) * 0.5 - y as f32 + translation[1];
                let [[xx, xy, dx], [yx, yy, dy]] = sampling.inverse;
                let (cx, cy) = if sampling.interpolation == 0 {
                    let bias = f32::EPSILON * 10_000.;
                    (-bias, bias)
                } else {
                    ((((shape.w ^ domain.w) & 1) as f32) * 0.5,
                     -(((shape.h ^ domain.h) & 1) as f32) * 0.5)
                };
                let u = xx * x + xy * y + dx + (shape.w as f32 - 1.) * 0.5 + cx;
                let v = (shape.h as f32 - 1.) * 0.5 - (yx * x + yy * y + dy) + cy;
                if let Some(gpu) = sampling.gpu_filter {
                    return gpu.sample(pixels, shape, u, v, sampling.extension);
                }
                if sampling.interpolation == 3 && (xx.hypot(xy) >= 1.1 || yx.hypot(yy) >= 1.1) {
                    let dim = glam::DVec2::new(shape.w as f64, shape.h as f64);
                    let uv = glam::DVec2::new(f64::from(u) + 0.5, dim.y - f64::from(v) - 0.5) / dim;
                    let du = glam::DVec2::new(xx.into(), yx.into()) / dim;
                    let dv = glam::DVec2::new(xy.into(), yy.into()) / dim;
                    return super::tracking::sample_projective_extended(pixels, shape, uv, du, dv, sampling.extension);
                }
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

    fn sample_centered(shape: Shape, pixels: &[Pixel], domain: Shape, translation: [f32; 2], x: usize, y: usize) -> Pixel {
        if shape == domain && translation == [0.; 2] {
            return pixels[y * shape.w + x];
        }
        // Blender aligns pixel centers rather than filtering across a difference in parity.
        let x = x as i64 + (shape.w as i64 - domain.w as i64 + 1).div_euclid(2);
        let y = y as i64 + (shape.h as i64 - domain.h as i64).div_euclid(2);
        if translation != [0.; 2] {
            return sample(pixels, shape, x as f32 + translation[0], y as f32 - translation[1], 1, [0; 2]);
        }
        extended_index(x, shape.w, 0).zip(extended_index(y, shape.h, 0))
            .map_or([0.; 4], |(x, y)| pixels[y * shape.w + x])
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
                frame_pixels(*shape, self.sampler_in_domain(*shape, [0.; 2])),
            )
        } else {
            self.clone()
        }
    }

    /// Materialize the input relative to the target domain without discarding the caller's
    /// domain metadata. A realized source can be shared when its extent and origin match.
    pub fn realize_in_domain(&self, shape: Shape, translation: [f32; 2]) -> Self {
        if let Self::Transformed(_, source, sampling) = self {
            if source.shape() == Some(shape) && sampling.matches_origin(translation) {
                return source.as_ref().clone();
            }
        } else if self.shape() == Some(shape) && translation == [0.; 2] {
            return self.clone();
        }
        Self::owned(shape, frame_pixels(shape, self.sampler_in_domain(shape, translation)))
    }

    pub fn transformed(&self, shape: Shape, sampling: Sampling) -> Self {
        if let Self::Transformed(_, source, prev) = self {
            Self::Transformed(shape, Arc::clone(source), prev.then(sampling))
        } else {
            Self::Transformed(shape, Arc::new(self.clone()), sampling)
        }
    }

    pub fn transformed_to_bounds(&self, sampling: Sampling) -> Result<Self, CommandError> {
        let (source, sampling) = match self {
            Self::Transformed(_, source, previous) => (Arc::clone(source), previous.then(sampling)),
            source => (Arc::new(source.clone()), sampling),
        };
        let [w, h] = transformed_dimensions(source.shape().expect("transform source extent"), sampling.forward);
        Ok(Self::Transformed(Shape::new(w as u32, h as u32)?, source, sampling))
    }

    pub fn translation(&self) -> [f32; 2] {
        match self {
            Self::Transformed(_, _, sampling) => [sampling.forward[0][2], sampling.forward[1][2]],
            _ => [0.; 2],
        }
    }

    /// A realized operation domain keeps translation and resampling options, but not scale/rotation.
    pub fn realized_domain(&self) -> Option<Sampling> {
        let Self::Transformed(_, _, sampling) = self else { return None };
        let [x, y] = self.translation();
        if [x, y] == [0.; 2] && sampling.interpolation == 1 && sampling.extension == [0; 2] {
            return None;
        }
        Some(Sampling {
            inverse: [[1., 0., -x], [0., 1., -y]],
            forward: [[1., 0., x], [0., 1., y]],
            interpolation: sampling.interpolation,
            extension: sampling.extension,
            gpu_filter: None,
        })
    }

    pub fn on_domain(self, shape: Shape, domain: Option<Sampling>) -> Self {
        match domain {
            Some(domain) => Self::Transformed(shape, Arc::new(self), domain),
            None => self,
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
                let [w, h] = transformed_dimensions(resolution, forward());
                vector(w, h)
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
                Self::owned(shape, frame_pixels(shape, |x, y| f(pixels[y * shape.w + x])))
            }
            Self::Transformed(shape, ..) => Self::owned(
                shape,
                frame_pixels(shape, |x, y| f(self.pixel(shape, x, y))),
            ),
            Self::Owned(shape, mut pixels) => {
                if let Some(data) = Arc::get_mut(&mut pixels) {
                    for_rows(shape, data, |_, _, p| *p = f(*p));
                    Self::Owned(shape, pixels)
                } else {
                    Self::owned(shape, frame_pixels(shape, |x, y| f(pixels[y * shape.w + x])))
                }
            }
        }
    }

    pub fn into_frame(self, frame: Shape) -> Vec<Pixel> {
        match self {
            Self::Constant(c) => vec![c; frame.len()],
            Self::Owned(shape, data) if shape == frame => Arc::unwrap_or_clone(data),
            Self::Borrowed(shape, data) if shape == frame => data.to_vec(),
            Self::Transformed(shape, source, sampling)
                if shape == frame && source.shape() == Some(frame) && sampling.matches_origin([0.; 2]) =>
            {
                Arc::unwrap_or_clone(source).into_frame(frame)
            }
            _ => frame_pixels(frame, self.sampler_in_domain(frame, [0.; 2])),
        }
    }
}

pub(super) fn flip_rows<T: Send>(shape: Shape, pixels: &mut [T]) {
    let pairs = shape.h / 2;
    let (first, rest) = pixels.split_at_mut(pairs * shape.w);
    let last = &mut rest[(shape.h % 2) * shape.w..];
    if pixels_for_parallel(shape) {
        first.par_chunks_mut(shape.w).zip(last.par_chunks_mut(shape.w).rev())
            .for_each(|(a, b)| a.swap_with_slice(b));
    } else {
        for (a, b) in first.chunks_mut(shape.w).zip(last.chunks_mut(shape.w).rev()) {
            a.swap_with_slice(b);
        }
    }
}

fn pixels_for_parallel(shape: Shape) -> bool {
    shape.len() >= 65_536
}

pub(super) fn frame_pixels(shape: Shape, f: impl Fn(usize, usize) -> Pixel + Sync) -> Vec<Pixel> {
    raster(shape, f)
}

pub(super) fn raster<T: Copy + Send>(shape: Shape, f: impl Fn(usize, usize) -> T + Sync) -> Vec<T> {
    let mut out = Vec::with_capacity(shape.len());
    for_rows(shape, &mut out.spare_capacity_mut()[..shape.len()], |x, y, dst| {
        dst.write(f(x, y));
    });
    // Every element was initialized by its row; T has no destructor if a worker panics.
    unsafe { out.set_len(shape.len()) };
    out
}

pub(super) fn write_raster<T: Send>(shape: Shape, out: &mut [T], f: impl Fn(usize, usize) -> T + Sync) {
    for_rows(shape, out, |x, y, dst| *dst = f(x, y));
}

pub(super) fn for_rows<T: Send>(shape: Shape, out: &mut [T], f: impl Fn(usize, usize, &mut T) + Sync) {
    let row = |(y, row): (usize, &mut [T])| {
        for (x, dst) in row.iter_mut().enumerate() {
            f(x, y, dst);
        }
    };
    if pixels_for_parallel(shape) {
        out.par_chunks_mut(shape.w).enumerate().for_each(row);
    } else {
        out.chunks_mut(shape.w).enumerate().for_each(row);
    }
}

pub(super) fn extended_index(v: i64, n: usize, mode: i32) -> Option<usize> {
    let n = n as i64;
    match mode {
        1 => Some(v.clamp(0, n - 1) as usize),
        2 => Some(v.rem_euclid(n) as usize),
        _ => (0..n).contains(&v).then_some(v as usize),
    }
}

pub(super) fn sample(
    p: &[Pixel],
    size: Shape,
    x: f32,
    y: f32,
    interp: i32,
    extend: [i32; 2],
) -> Pixel {
    let get = |x: i64, y: i64| {
        extended_index(x, size.w, extend[0])
            .zip(extended_index(y, size.h, extend[1]))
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

/// Follow Blender's data-window → compositor → normalized-sampler matrix order.
fn normalized_sampler(sampling: Sampling, source: Shape, target: Shape, [x, y]: [f32; 2]) -> [[f32; 3]; 2] {
    let [w, h] = [source.w as f32, source.h as f32];
    let sx = -(w * 0.5) - ((source.w ^ target.w) & 1) as f32 * 0.5;
    let sy = -(h * 0.5) - ((source.h ^ target.h) & 1) as f32 * 0.5;
    let ox = x - target.w as f32 * 0.5;
    let oy = y - target.h as f32 * 0.5;
    std::array::from_fn(|i| {
        let [a, b, t] = sampling.inverse[i];
        let scale = [w.recip(), h.recip()][i];
        let origin = (a * ox + b * oy + (t - [sx, sy][i])) * scale;
        let a = a * scale;
        let b = b * scale;
        [a, b, a * 0.5 + b * 0.5 + origin]
    })
}

fn sample_bilinear_bottom_up(pixels: &[Pixel], shape: Shape, x: f32, y: f32, extend: [i32; 2], rgba: bool) -> Pixel {
    let get = |x, y| {
        extended_index(x, shape.w, extend[0]).zip(extended_index(y, shape.h, extend[1]))
            .map_or([0.; 4], |(x, y)| pixels[(shape.h - 1 - y) * shape.w + x])
    };
    let (ix, iy) = (x.floor(), y.floor());
    let (u, v) = (x - ix, y - iy);
    let [a, b, c, d] = [get(ix as i64, iy as i64), get((x + 1.).floor() as i64, iy as i64),
        get(ix as i64, (y + 1.).floor() as i64), get((x + 1.).floor() as i64, (y + 1.).floor() as i64)];
    let [wa, wb, wc, wd] = [(1. - u) * (1. - v), u * (1. - v), (1. - u) * v, u * v];
    // Blender pairs the rows for RGBA; scalar and vector channels sum in tap order.
    // White Noise hashes the resulting bits, so these orders are observably different.
    std::array::from_fn(|i| {
        let top = wa * a[i] + wb * b[i];
        if rgba { top + (wc * c[i] + wd * d[i]) } else { (top + wc * c[i]) + wd * d[i] }
    })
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

pub(super) fn rgb_map(mut p: Pixel, f: impl Fn(f32) -> f32) -> Pixel {
    p[..3].iter_mut().for_each(|v| *v = f(*v));
    p
}

pub(super) fn scalar(v: f32) -> Pixel {
    [v, 0., 0., 0.]
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::handlers::render) enum ValueType {
    Float,
    Bool,
    Color,
    Vector2,
    Vector,
    Vector4,
    Menu,
    Context,
    Bundle,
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
            4 => Self::Bool,
            7 | 8 | 14 | 16 | 19 => Self::Context,
            15 => Self::Menu,
            17 => Self::Bundle,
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
            Self::Bool => scalar(f32::from(d.int("value") != 0)),
            Self::Float if socket.int("type") == 6 => scalar(d.int("value") as f32),
            Self::Float => scalar(d.float("value")),
            Self::Menu => scalar(d.int("value") as f32),
            Self::Context | Self::Bundle => [0.; 4],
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

    pub fn effect_input(self, socket: Record<'_>, property: Record<'_>) -> Option<Pixel> {
        let tag=property.int("type");
        match self {
            Self::Bool if matches!(tag,1|10) => Some(scalar(f32::from(property.int("data.val") != 0))),
            Self::Float if socket.int("type") == 6 && matches!(tag,1|10) =>
                Some(scalar(property.int("data.val") as f32)),
            Self::Menu if tag==1 => Some(scalar(property.int("data.val") as f32)),
            Self::Float if tag==2 => Some(scalar(property.float("data.val"))),
            Self::Float if tag==8 => {
                let lo=property.int("data.val") as u32 as u64;
                let hi=property.int("data.val2") as u32 as u64;
                Some(scalar(f64::from_bits(lo|hi<<32) as f32))
            }
            Self::Color|Self::Vector2|Self::Vector|Self::Vector4 if tag==5 => {
                let len=usize::try_from(property.int("len")).ok()?.min(4);
                let data=property.data("data.pointer")?;
                let mut pixel=[0.;4];
                for (i,slot) in pixel.iter_mut().take(len).enumerate(){
                    *slot=match property.int("subtype"){
                        1=>i32::from_le_bytes(data.get(i*4..i*4+4)?.try_into().ok()?) as f32,
                        2=>f32::from_le_bytes(data.get(i*4..i*4+4)?.try_into().ok()?),
                        8=>f64::from_le_bytes(data.get(i*8..i*8+8)?.try_into().ok()?) as f32,
                        _=>return None,
                    };
                }
                Some(pixel)
            }
            _=>None,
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
            (Self::Context | Self::Bundle, _) | (_, Self::Context | Self::Bundle) | (Self::Menu, Self::Color) => [0.; 4],
            (_, Self::Float | Self::Menu) => scalar(f()),
            (Self::Vector2, Self::Bool) => scalar(f32::from(p[..2].iter().any(|&v| v != 0.))),
            (Self::Vector, Self::Bool) => scalar(f32::from(p[..3].iter().any(|&v| v != 0.))),
            (Self::Vector4, Self::Bool) => scalar(f32::from(p.iter().any(|&v| v != 0.))),
            (_, Self::Bool) => scalar(f32::from(f() > 0.)),
            (Self::Vector2 | Self::Vector, Self::Color) => [p[0], p[1], p[2], 1.],
            (Self::Vector4, Self::Color) | (Self::Color, Self::Vector4) => p,
            (Self::Float | Self::Bool | Self::Menu, Self::Color) => [p[0], p[0], p[0], 1.],
            (Self::Float | Self::Bool | Self::Menu, Self::Vector2) => [p[0], p[0], 0., 0.],
            (Self::Float | Self::Bool | Self::Menu, _) => [p[0], p[0], p[0], 0.],
            (_, Self::Vector2) => [p[0], p[1], 0., 0.],
            _ => [p[0], p[1], p[2], 0.],
        }
    }
}

//! Value, color, texture and context nodes of the realtime shader program,
//! following Blender's `gpu/shaders/material` kernels.
use crate::blend_bridge::eval::{
    node_noise::{hash_float_to_float, hash_float_to_float3, hash_float2_to_float, hash4, uint_to_float_01},
    nodes_mesh::{gn_math::integer_math, gn_texture_nodes::radial,
        gn_textures::{VoronoiParams, eval_voronoi, hsv_to_rgb, mix_color, rgb_to_hsv}, map_range},
};
use glam::{EulerRot, Quat, Vec3, Vec4};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ColorSpace { Rgb, Hsv, Hsl }

#[derive(Clone, Copy)]
pub(super) enum VoronoiOutput { Distance, Color, Position, W, Radius }

#[derive(Clone, Copy)]
pub(super) enum Context {
    Fresnel, LayerFresnel, LayerFacing, Incoming, Backfacing, Tangent,
    CameraRay, OtherRay, RayLength, ViewVector, ViewDepth, ViewDistance,
    Location, Color, Alpha, ObjectIndex, MaterialIndex, Random,
    CameraCoord, WindowCoord, Reflection,
}

/// A color or vector curve baked over `lo..hi`, matching Cycles' 257-entry ramp.
pub(super) struct Curve { pub extrapolate: bool, pub lo: f32, pub hi: f32, pub table: Box<[Vec3]>, pub scalar: bool }

impl Curve {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let word = |at: usize| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(at..at+4)?.try_into().ok()?)) };
        let kind = word(8)?;
        let extrapolate = word(12)? != 0;
        let lo = f32::from_bits(word(16)?);
        let hi = f32::from_bits(word(20)?);
        let scalar = kind == 2;
        let stride = if scalar { 1 } else { 3 };
        let mut table = Vec::with_capacity(257);
        for i in 0..257 {
            let at = 24 + i*stride*4;
            let first = f32::from_bits(word(at)?);
            table.push(if scalar { Vec3::splat(first) } else {
                Vec3::new(first,f32::from_bits(word(at+4)?),f32::from_bits(word(at+8)?))
            });
        }
        Some(Self { extrapolate,lo,hi,table:table.into(),scalar })
    }

    fn lookup(&self, x: f32) -> Vec3 {
        let last = self.table.len()-1;
        if self.extrapolate && !(0. ..=1.).contains(&x) {
            let (edge,next,x) = if x < 0. { (self.table[0],self.table[1],-x) }
                else { (self.table[last],self.table[last-1],x-1.) };
            return edge + (edge-next)*(x*last as f32);
        }
        let f = x.clamp(0.,1.)*last as f32;
        let i = (f as usize).min(last);
        let t = f-i as f32;
        if t > 0. && i < last { self.table[i].lerp(self.table[i+1],t) } else { self.table[i] }
    }

    fn apply(&self, fac: f32, value: Vec4) -> Vec4 {
        let relative = (value.truncate()-Vec3::splat(self.lo))/(self.hi-self.lo);
        let mapped = if self.scalar { Vec3::splat(self.lookup(relative.x).x) }
            else { Vec3::new(self.lookup(relative.x).x,self.lookup(relative.y).y,self.lookup(relative.z).z) };
        value.truncate().lerp(mapped,fac).extend(value.w)
    }
}

pub(super) enum Kind {
    MixColor { blend: i32, clamp_factor: bool, clamp_result: bool },
    MixVector { clamp: bool, non_uniform: bool },
    VectorMath { op: usize, value: bool },
    BoolMath(usize),
    IntMath(i16),
    GetVectorComponent,
    VectorRotate { axis: usize, invert: bool },
    Radial { out: u8, normalize: bool },
    CombineColor(ColorSpace),
    SeparateColor(ColorSpace, usize),
    Hsv,
    Gamma,
    BrightContrast,
    Curve(Box<Curve>),
    VectorMapRange { interpolation: i32, clamp: bool },
    Voronoi { dim: usize, feature: i32, metric: i32, normalize: bool, output: VoronoiOutput },
    Brick { offset: f32, squash: f32, offset_frequency: i32, squash_frequency: i32, factor: bool },
    Magic { depth: i32, factor: bool },
    WhiteNoise { dim: usize, color: bool },
    Blackbody,
    Normal { direction: Vec3, dot: bool },
    VectorTransform { point: bool, normal: bool, from: usize, to: usize },
    Context(Context),
}

pub(super) const VECTOR_MATH: &[&str] = &["add", "subtract", "multiply", "divide", "cross_product", "project",
    "reflect", "dot_product", "distance", "length", "scale", "normalize", "snap", "floor", "ceil", "modulo",
    "fraction", "absolute", "minimum", "maximum", "wrap", "sine", "cosine", "tangent", "refract",
    "faceforward", "multiply_add", "power", "sign", "round"];

pub(super) const BLEND_TYPES: &[&str] = &["mix", "add", "multiply", "subtract", "screen", "divide", "difference",
    "darken", "lighten", "overlay", "dodge", "burn", "hue", "saturation", "value", "color", "soft_light",
    "linear_light", "exclusion"];

fn safe_divide(a: f32, b: f32) -> f32 { if b != 0. { a/b } else { 0. } }
fn compatible_mod(a: f32, b: f32) -> f32 { if b != 0. { a - (a/b).trunc()*b } else { 0. } }
fn compatible_pow(x: f32, y: f32) -> f32 {
    if y == 0. { return 1.; }
    if x < 0. {
        if y.fract() != 0. { return 0.; }
        return if (y as i64) & 1 == 0 { (-x).powf(y) } else { -(-x).powf(y) };
    }
    if x == 0. { return 0.; }
    x.powf(y)
}
fn wrap(a: f32, b: f32, c: f32) -> f32 {
    let range = b-c;
    if range != 0. { a - range*((a-c)/range).floor() } else { c }
}
fn zip(a: Vec3, b: Vec3, f: impl Fn(f32,f32) -> f32) -> Vec3 { Vec3::new(f(a.x,b.x),f(a.y,b.y),f(a.z,b.z)) }
fn each(a: Vec3, f: impl Fn(f32) -> f32) -> Vec3 { Vec3::new(f(a.x),f(a.y),f(a.z)) }

fn vector_math(op: usize, a: Vec3, b: Vec3, c: Vec3, scale: f32) -> (Vec3, f32) {
    let normalized = |v: Vec3| if v.length_squared() > 1e-35 { v.normalize() } else { Vec3::ZERO };
    let vector = match op {
        0 => a+b, 1 => a-b, 2 => a*b, 3 => zip(a,b,safe_divide), 4 => a.cross(b),
        5 => { let d = b.length_squared(); if d != 0. { b*(a.dot(b)/d) } else { Vec3::ZERO } }
        6 => { let n = normalized(b); a - n*(2.*n.dot(a)) }
        7 => return (Vec3::ZERO,a.dot(b)),
        8 => return (Vec3::ZERO,a.distance(b)),
        9 => return (Vec3::ZERO,a.length()),
        10 => a*scale,
        11 => a.normalize_or_zero(),
        12 => each(zip(a,b,safe_divide),f32::floor)*b,
        13 => each(a,f32::floor),
        14 => each(a,f32::ceil),
        15 => zip(a,b,compatible_mod),
        16 => a - each(a,f32::floor),
        17 => a.abs(),
        18 => a.min(b),
        19 => a.max(b),
        20 => Vec3::new(wrap(a.x,b.x,c.x),wrap(a.y,b.y,c.y),wrap(a.z,b.z,c.z)),
        21 => each(a,f32::sin),
        22 => each(a,f32::cos),
        23 => each(a,f32::tan),
        24 => {
            let n = normalized(b);
            let d = n.dot(a);
            let k = 1. - scale*scale*(1.-d*d);
            if k < 0. { Vec3::ZERO } else { a*scale - n*(scale*d+k.sqrt()) }
        }
        25 => if c.dot(b) < 0. { a } else { -a },
        26 => a*b+c,
        27 => zip(a,b,compatible_pow),
        28 => each(a,|v| if v > 0. { 1. } else if v < 0. { -1. } else { 0. }),
        _ => each(a,|v| (v+0.5).floor()),
    };
    (vector,0.)
}

fn rgb_to_hsl(c: Vec3) -> Vec3 {
    let max = c.max_element();
    let min = c.min_element();
    let l = ((max+min)*0.5).min(1.);
    if max == min { return Vec3::new(0.,0.,l); }
    let delta = max-min;
    let s = if l > 0.5 { delta/(2.-max-min) } else { delta/(max+min) };
    let h = if max == c.x { (c.y-c.z)/delta + if c.y < c.z { 6. } else { 0. } }
        else if max == c.y { (c.z-c.x)/delta+2. } else { (c.x-c.y)/delta+4. };
    Vec3::new(h/6.,s,l)
}

fn hsl_to_rgb(c: Vec3) -> Vec3 {
    let nr = ((c.x*6.-3.).abs()-1.).clamp(0.,1.);
    let ng = (2.-(c.x*6.-2.).abs()).clamp(0.,1.);
    let nb = (2.-(c.x*6.-4.).abs()).clamp(0.,1.);
    let chroma = (1.-(2.*c.z-1.).abs())*c.y;
    Vec3::new((nr-0.5)*chroma+c.z,(ng-0.5)*chroma+c.z,(nb-0.5)*chroma+c.z)
}

fn integer_noise(n: i32) -> f32 {
    let mut nn = (n as u32).wrapping_add(1013) & 0x7fff_ffff;
    nn = (nn >> 13) ^ nn;
    nn = nn.wrapping_mul(nn.wrapping_mul(nn).wrapping_mul(60493).wrapping_add(19990303))
        .wrapping_add(1376312589) & 0x7fff_ffff;
    0.5*(nn as f32/1073741824.)
}

/// Returns (tint, mortar factor).
fn brick(p: Vec3, mortar_size: f32, mortar_smooth: f32, bias: f32, mut width: f32, row_height: f32,
    offset_amount: f32, offset_frequency: i32, squash: f32, squash_frequency: i32,
) -> (f32, f32) {
    let row = (p.y/row_height).floor() as i32;
    let mut offset = 0.;
    if offset_frequency != 0 && squash_frequency != 0 {
        width *= if row % squash_frequency != 0 { 1. } else { squash };
        offset = if row % offset_frequency != 0 { 0. } else { width*offset_amount };
    }
    let column = ((p.x+offset)/width).floor() as i32;
    let x = (p.x+offset) - width*column as f32;
    let y = p.y - row_height*row as f32;
    let tint = (integer_noise((row << 16).wrapping_add(column & 0xffff))+bias).clamp(0.,1.);
    let mut distance = x.min(y).min((width-x).min(row_height-y));
    if distance >= mortar_size { return (tint,0.); }
    if mortar_smooth == 0. { return (tint,1.); }
    distance = 1. - distance/mortar_size;
    let t = (distance/mortar_smooth).clamp(0.,1.);
    (tint,t*t*(3.-2.*t))
}

fn magic(p: Vec3, distortion: f32, depth: i32) -> Vec3 {
    let tau = std::f32::consts::TAU;
    let p = each(p,|v| v - tau*(v/tau).floor());
    let mut x = ((p.x+p.y+p.z)*5.).sin();
    let mut y = ((-p.x+p.y-p.z)*5.).cos();
    let mut z = -((-p.x-p.y+p.z)*5.).cos();
    if depth > 0 {
        x *= distortion; y *= distortion; z *= distortion;
        y = -(x-y+z).cos(); y *= distortion;
        if depth > 1 { x = (x-y-z).cos(); x *= distortion; }
        if depth > 2 { z = (-x-y-z).sin(); z *= distortion; }
        if depth > 3 { x = -(-x+y-z).cos(); x *= distortion; }
        if depth > 4 { y = -(-x+y+z).sin(); y *= distortion; }
        if depth > 5 { y = -(-x+y+z).cos(); y *= distortion; }
        if depth > 6 { x = (x+y+z).cos(); x *= distortion; }
        if depth > 7 { z = (x+y-z).sin(); z *= distortion; }
        if depth > 8 { x = -(-x-y+z).cos(); x *= distortion; }
        if depth > 9 { y = -(x-y+z).sin(); y *= distortion; }
    }
    if distortion != 0. {
        let d = distortion*2.;
        x /= d; y /= d; z /= d;
    }
    Vec3::new(0.5-x,0.5-y,0.5-z)
}

fn hash_float4(k: [f32;4]) -> f32 { uint_to_float_01(hash4(k[0].to_bits(),k[1].to_bits(),k[2].to_bits(),k[3].to_bits())) }

fn white_noise(dim: usize, v: Vec3, w: f32) -> (f32, Vec3) {
    match dim {
        1 => (hash_float_to_float(w),
            Vec3::new(hash_float_to_float(w),hash_float2_to_float([w,1.]),hash_float2_to_float([w,2.]))),
        2 => (hash_float2_to_float([v.x,v.y]),
            Vec3::new(hash_float2_to_float([v.x,v.y]),hash_float_to_float3([v.x,v.y,1.]),hash_float_to_float3([v.x,v.y,2.]))),
        3 => (hash_float_to_float3(v.to_array()),
            Vec3::new(hash_float_to_float3(v.to_array()),hash_float4([v.x,v.y,v.z,1.]),hash_float4([v.x,v.y,v.z,2.]))),
        _ => (hash_float4([v.x,v.y,v.z,w]),
            Vec3::new(hash_float4([v.x,v.y,v.z,w]),hash_float4([v.z,v.x,v.y,w]),hash_float4([w,v.z,v.y,v.x]))),
    }
}

fn number(v: f32) -> Vec4 { Vec3::splat(v).extend(1.) }
fn scalar(v: Vec4) -> f32 {
    if v.x == v.y && v.x == v.z { v.x } else { v.truncate().dot(Vec3::new(0.2126,0.7152,0.0722)) }
}

impl Kind {
    /// Evaluate a context-free node over its inputs in declaration order.
    pub fn eval(&self, input: &[Vec4]) -> Vec4 {
        let a = |i: usize| input[i];
        let v = |i: usize| input[i].truncate();
        let n = |i: usize| scalar(input[i]);
        match self {
            &Kind::MixColor { blend, clamp_factor, clamp_result } =>
                Vec4::from_array(mix_color(blend,n(0),a(1).to_array(),a(2).to_array(),clamp_factor,clamp_result)),
            &Kind::MixVector { clamp, non_uniform } => {
                let factor = if non_uniform { v(0) } else { Vec3::splat(n(0)) };
                let factor = if clamp { factor.clamp(Vec3::ZERO,Vec3::ONE) } else { factor };
                (v(1)*(Vec3::ONE-factor)+v(2)*factor).extend(1.)
            }
            &Kind::VectorMath { op, value } => {
                let (vector,scalar) = vector_math(op,v(0),v(1),v(2),n(3));
                if value { number(scalar) } else { vector.extend(1.) }
            }
            &Kind::BoolMath(op) => {
                let (a,b) = (n(0) != 0.,n(1) != 0.);
                number(f32::from(match op {
                    0 => a && b, 1 => a || b, 2 => !a, 3 => !(a && b), 4 => !(a || b),
                    5 => a == b, 6 => a != b, 7 => !a || b, _ => a && !b,
                }))
            }
            &Kind::IntMath(op) => number(integer_math(op,n(0) as i32,n(1) as i32,n(2) as i32) as f32),
            Kind::GetVectorComponent => {
                let index = n(1) as i32;
                number(if (0..3).contains(&index) { v(0)[index as usize] } else { 0. })
            }
            &Kind::VectorRotate { axis, invert } => {
                let center = v(1);
                let q = if axis == 4 {
                    let rotation = v(4);
                    let q = Quat::from_euler(EulerRot::XYZEx,rotation.x,rotation.y,rotation.z);
                    if invert { q.conjugate() } else { q }
                } else {
                    let axis = match axis { 1 => Vec3::X, 2 => Vec3::Y, 3 => Vec3::Z, _ => v(2).normalize_or_zero() };
                    if axis == Vec3::ZERO { return a(0); }
                    Quat::from_axis_angle(axis,if invert { -n(3) } else { n(3) })
                };
                (center + q*(v(0)-center)).extend(1.)
            }
            &Kind::Radial { out, normalize } => {
                let coord = v(0).to_array();
                let sides = n(1);
                if out == 1 { return number(radial::id(coord,sides)); }
                let [x,y,width,rotation] = radial::evaluate(coord,sides,n(2),normalize);
                match out { 0 => Vec4::new(x,y,0.,1.), 2 => number(width), _ => number(rotation) }
            }
            &Kind::CombineColor(space) => {
                let c = Vec3::new(n(0),n(1),n(2));
                match space { ColorSpace::Rgb => c, ColorSpace::Hsv => Vec3::from_array(hsv_to_rgb(c.to_array())),
                    ColorSpace::Hsl => hsl_to_rgb(c) }.extend(1.)
            }
            &Kind::SeparateColor(space, channel) => {
                let c = match space { ColorSpace::Rgb => v(0), ColorSpace::Hsv => Vec3::from_array(rgb_to_hsv(v(0).to_array())),
                    ColorSpace::Hsl => rgb_to_hsl(v(0)) };
                number(c[channel])
            }
            // hue, saturation, value, fac, color
            Kind::Hsv => {
                let color = a(4);
                let mut hsv = Vec3::from_array(rgb_to_hsv(color.truncate().to_array()));
                hsv.x = (hsv.x+n(0)+0.5).rem_euclid(1.);
                hsv.y = (hsv.y*n(1)).clamp(0.,1.);
                hsv.z *= n(2);
                color.lerp(Vec3::from_array(hsv_to_rgb(hsv.to_array())).extend(color.w),n(3))
            }
            Kind::Gamma => {
                let gamma = n(1);
                each(v(0),|c| if c > 0. { compatible_pow(c,gamma) } else { c }).extend(a(0).w)
            }
            // color, bright, contrast
            Kind::BrightContrast => {
                let (bright,contrast) = (n(1),n(2));
                let (scale,offset) = (1.+contrast,bright-contrast*0.5);
                each(v(0),|c| (scale*c+offset).max(0.)).extend(a(0).w)
            }
            // fac, value
            Kind::Curve(curve) => curve.apply(n(0),a(1)),
            // vector, from_min, from_max, to_min, to_max, steps
            &Kind::VectorMapRange { interpolation, clamp } => Vec3::from_array(std::array::from_fn(|i|
                map_range(interpolation,clamp,[v(0)[i],v(1)[i],v(2)[i],v(3)[i],v(4)[i],v(5)[i]]))).extend(1.),
            // vector, w, scale, detail, roughness, lacunarity, smoothness, exponent, randomness
            &Kind::Voronoi { dim, feature, metric, normalize, output } => {
                let w = n(1);
                let p = v(0);
                let coord = if dim == 1 { [w,0.,0.,0.] } else { [p.x,p.y,p.z,w] };
                let out = eval_voronoi(coord,n(2),n(3),n(4),n(5),VoronoiParams {
                    dim, feature, metric, normalize, exponent:n(7), smoothness:(n(6)*0.5).clamp(0.,0.5), randomness:n(8),
                });
                match output {
                    VoronoiOutput::Distance => number(out.distance),
                    VoronoiOutput::Color => Vec4::from_array(out.color),
                    VoronoiOutput::Position => Vec3::new(out.position[0],out.position[1],out.position[2]).extend(1.),
                    VoronoiOutput::W => number(out.position[if dim == 1 { 0 } else { 3 }]),
                    VoronoiOutput::Radius => number(out.radius),
                }
            }
            // vector, color1, color2, mortar, scale, mortar_size, mortar_smooth, bias, brick_width, row_height
            &Kind::Brick { offset, squash, offset_frequency, squash_frequency, factor } => {
                let (tint,f) = brick(v(0)*n(4),n(5),n(6),n(7),n(8),n(9),offset,offset_frequency,squash,squash_frequency);
                if factor { return number(f); }
                let base = if f != 1. { a(1)*(1.-tint)+a(2)*tint } else { a(1) };
                base.lerp(a(3),f)
            }
            // vector, scale, distortion
            &Kind::Magic { depth, factor } => {
                let color = magic(v(0)*n(1),n(2),depth);
                if factor { number(color.element_sum()/3.) } else { color.extend(1.) }
            }
            // vector, w
            &Kind::WhiteNoise { dim, color } => {
                let (value,rgb) = white_noise(dim,v(0),n(1));
                if color { rgb.extend(1.) } else { number(value) }
            }
            Kind::Blackbody => Vec3::from_array(crate::blend_bridge::light_temperature_rgb(n(0))).extend(1.),
            &Kind::Normal { direction, dot } => {
                let direction = direction.normalize_or_zero();
                if dot { number(v(0).normalize_or_zero().dot(direction)) } else { direction.extend(0.) }
            }
            Kind::VectorTransform { .. } | Kind::Context(_) => unreachable!("context nodes are evaluated by the program"),
        }
    }
}

/// Blender's `fresnel_dielectric_cos`.
pub(super) fn fresnel(cosine: f32, eta: f32) -> f32 {
    let c = cosine.abs();
    let g = eta*eta-1.+c*c;
    if g <= 0. { return 1.; }
    let g = g.sqrt();
    let a = (g-c)/(g+c);
    let b = (c*(g+c)-1.)/(c*(g-c)+1.);
    0.5*a*a*(1.+b*b)
}

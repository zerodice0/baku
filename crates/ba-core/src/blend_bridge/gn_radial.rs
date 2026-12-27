use glam::Vec2;
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum Output { Coordinates, Id, Width, Rotation }

struct Segment {
    radial: f32,
    across: f32,
    width: f32,
    rotation: f32,
}

fn ray_circle(center: Vec2, radius: f32, angle: f32) -> f32 {
    let (sin, cos) = angle.sin_cos();
    let d = sin * center.y + cos * center.x;
    d + (d * d + radius * radius - center.x * center.x - center.y * center.y).sqrt()
}

#[derive(Clone, Copy)]
struct Bevel {
    span: f32,
    start: f32,
    roundness: f32,
}

impl Bevel {
    fn new(span: f32, roundness: f32) -> Self {
        Self { span, start: span - ((1. - roundness) * span.tan()).atan(), roundness }
    }

    fn spline(self) -> f32 { (1. - self.roundness) * self.start }

    fn straight_norm(self, radius: f32) -> f32 {
        radius * (self.span - self.start).tan() + self.spline() * (0.5 * radius + 0.5) + self.roundness * self.start
    }

    fn straight(self, radius: f32, signed: f32, normalize: bool) -> f32 {
        let value = radius * signed.abs().tan().copysign(signed);
        if normalize { value / self.straight_norm(radius) } else { value }
    }

    fn arc(self, cone: f32, radius: f32, angle: f32, signed: f32, normalize: bool) -> f32 {
        let progress = self.start - angle.abs();
        let spline = self.spline();
        let beta = self.span - self.start;
        let radial_cos = radius * beta.cos();
        let radial_sin = radius * beta.sin();
        let across = radial_sin + if progress < spline {
            radial_cos * progress + 0.5 * (1. - radial_cos) * progress * progress / spline
        } else {
            spline * (0.5 * radial_cos - 0.5) + progress
        };
        let across = if signed < 0. { -across } else { across };
        if normalize {
            let a = self.straight_norm(cone);
            let b = radial_sin + spline * (0.5 * radial_cos + 0.5) + self.roundness * self.start;
            let t = progress / self.start;
            across / ((1. - t) * a + t * b)
        } else { across }
    }

    fn width(self, ratio: f32) -> f32 {
        (self.span - self.start).tan() + ratio * (self.spline() * (0.5 / ratio + 0.5) + self.roundness * self.start)
    }
}

pub(crate) fn id(coord: [f32; 3], sides: f32) -> f32 {
    let [x, y, _] = coord;
    (sides.max(2.) * (y.atan2(x) / TAU + f32::from(y < 0.))).floor()
}

pub(crate) fn evaluate(coord: [f32; 3], sides: f32, roundness: f32, normalize: bool) -> [f32; 4] {
    let [x, y, _] = coord;
    let sides = sides.max(2.);
    let roundness = roundness.clamp(0., 1.);
    let signed = y.atan2(x);
    let theta = signed + f32::from(y < 0.) * TAU;
    let radius = (x * x + y * y).sqrt();
    let half = PI / sides;
    let span = 2. * half;
    let segment = (theta / span).floor();
    let sector = theta - segment * span;
    let rotation = segment * span + half;
    let short = PI - sides.floor() * half;
    let short_span = 2. * short;
    let edge = TAU - short_span;
    let frac = sides.fract() != 0.;
    let bevel = Bevel::new(half, roundness);
    let regular = |arc: bool, shape: Bevel| {
        if arc {
            let angle = if sector > half { sector - span } else { sector };
            let center = (1. - roundness) / half.cos();
            let radial = radius / ray_circle(Vec2::new(center, 0.), roundness, angle);
            Segment { radial, across: shape.arc(radial, radius, angle, sector - half, normalize),
                width: bevel.width(1.), rotation }
        } else {
            let radial = radius * (half - sector).cos();
            Segment { radial, across: shape.straight(radial, sector - half, normalize),
                width: bevel.width(1.), rotation }
        }
    };
    let signed_delta = sector - half;
    let result = if roundness == 0. {
        let last = frac && theta >= edge;
        let center = if last { short } else { half };
        let ratio = if last { half.cos() / short.cos() } else { 1. };
        let radial = ratio * radius * (center - sector).cos();
        let two = sides == 2.;
        let width = if two { 0. } else { center.tan() };
        let mut across = radial * (sector - center).abs().tan().copysign(sector - center);
        if normalize && !two { across /= radial * width; }
        Segment { radial, across, width, rotation: segment * span + center }
    } else if !frac {
        if roundness == 1. {
            Segment { radial: radius, across: if normalize { signed_delta / half } else { signed_delta },
                width: half, rotation }
        } else {
            regular(sector >= span - bevel.start || sector < bevel.start, bevel)
        }
    } else {
        let inner = Bevel::new(short, roundness);
        let last_radius = roundness * short.tan() / (0.5 * (half + short)).tan();
        let (sin, cos) = short.sin_cos();
        let distance = (short - inner.start).cos();
        let (inner_sin, inner_cos) = inner.start.sin_cos();
        let circle = Vec2::new(inner_cos / distance - last_radius * cos, last_radius * sin - inner_sin / distance);
        let outer_point = circle + last_radius * Vec2::new(half.cos(), half.sin());
        let outer_start = (outer_point.y / outer_point.x).atan();
        let outer = Bevel { span: half, start: outer_start, roundness: 1. - (half - outer_start).tan() / half.tan() };
        let full = roundness == 1.;
        let ratio = half.cos() / short.cos();
        if theta >= outer_start && theta < edge - outer_start {
            let end = if full { half } else { bevel.start };
            if (sector >= bevel.start && sector < span - bevel.start) || theta >= edge - end || theta < end {
                let outer_segment = theta >= edge - half || theta < half;
                let mut segment = regular(false, if outer_segment { outer } else { bevel });
                if full { segment.width = half; }
                segment
            } else if full {
                Segment { radial: radius, across: if normalize { signed_delta / half } else { signed_delta },
                    width: half, rotation }
            } else {
                regular(true, bevel)
            }
        } else if theta >= edge + inner.start && theta < TAU - inner.start {
            let radial = radius * (short - sector).cos();
            Segment { radial: radial * ratio, across: inner.straight(radial, sector - short, normalize)
                * if normalize { 1. } else { ratio }, width: inner.width(ratio), rotation: segment * span + short }
        } else {
            let angle = if theta >= edge - outer_start && theta < TAU - short { -(signed + short_span) } else { signed };
            let radial = radius / ray_circle(circle, last_radius, angle);
            if angle < 0. {
                let value = if full {
                    let value = (short + angle).copysign(sector - short);
                    if normalize { value / short } else { value * ratio }
                } else {
                    inner.arc(radial, radius, angle, sector - short, normalize) * if normalize { 1. } else { ratio }
                };
                Segment { radial: radial * ratio, across: value,
                    width: if full { ratio * short } else { inner.width(ratio) }, rotation: segment * span + short }
            } else {
                Segment { radial: radial * ratio, across: outer.arc(radial * ratio, radius, angle, signed_delta, normalize),
                    width: if full { half } else { bevel.width(1.) }, rotation }
            }
        }
    };
    let across = if x == 0. && y == 0. { 0. } else { result.across };
    if normalize { [0.5 * across + 0.5, result.radial, result.width, result.rotation] }
    else { [across, result.radial - 1., result.width, result.rotation] }
}

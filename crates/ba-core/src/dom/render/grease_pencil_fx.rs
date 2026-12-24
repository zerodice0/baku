use super::*;

#[derive(Clone, Copy)]
pub(super) struct Effect<'a> {
    record: Value<'a>,
    center: Vec2,
    factor: f32,
    coc: f32,
}
const TYPES: [&str; 9] = [
    "BlurShaderFxData",
    "ColorizeShaderFxData",
    "FlipShaderFxData",
    "GlowShaderFxData",
    "PixelShaderFxData",
    "RimShaderFxData",
    "ShadowShaderFxData",
    "SwirlShaderFxData",
    "WaveShaderFxData",
];
pub(super) fn supported(v: Value<'_>) -> bool {
    TYPES.contains(&v.ty())
}

pub(super) fn read<'a>(
    object: Value<'a>,
    model: Mat4,
    project: Project,
    preview: bool,
    scene: Option<Value<'_>>,
    side: &BlendSidecar,
    snapshot: &Snapshot,
) -> Vec<Effect<'a>> {
    // The renderer uses top-origin coordinates while the GP shaders use
    // bottom-origin screen UVs. Effect coordinates below use bottom origin.
    let position = |m: Mat4| {
        let p = project.coordinate(m.w_axis.truncate());
        (
            Vec2::new(p.x, project.half.y * 2. - p.y),
            if project.perspective {
                p.z.abs().max(1e-6)
            } else {
                1.
            },
        )
    };
    let scale = |m: Mat4| {
        (m.x_axis.truncate().length() + m.y_axis.truncate().length() + m.z_axis.truncate().length())
            / 3.
    };
    let mut result = Vec::new();
    for record in object
        .list("shader_fx")
        .take(gp::MAX_RECORDS)
        .filter(|f| supported(*f))
    {
        let mode = record.int("shaderfx.mode");
        if mode & if preview { 1 } else { 2 } == 0
            || preview
                && object.int("mode") & ((1 << 0) | (1 << 6) | (1 << 9)) != 0
                && mode & 4 == 0
        {
            continue;
        }
        let alternative = entity_matrix(side, snapshot, record.ptr("object"));
        let pivot = if record.ty() == "SwirlShaderFxData" {
            let Some(p) = alternative else {
                continue;
            };
            p
        } else if record.ty() == "ShadowShaderFxData" && record.int("flag") & 1 != 0 {
            alternative.unwrap_or(model)
        } else {
            model
        };
        let (center, w) = position(pivot);
        let factor = 2.
            * project.radius_scale
            * scale(if record.ty() == "SwirlShaderFxData" {
                pivot
            } else {
                model
            })
            / (2000. * w);
        let coc = if let Some(camera) = scene.and_then(|s| s.follow("camera"))
            && let Some(v) = camera.follow("data")
            && v.ty() == "Camera"
            && v.int("dof.flag") & 1 != 0
        {
            let lens = v.float("lens") * 0.001;
            let sensor = v.float(if v.int("sensor_fit") == 2 {
                "sensor_y"
            } else {
                "sensor_x"
            }) * 0.001;
            let focus = entity_matrix(side, snapshot, v.ptr("dof.focus_object"))
                .zip(entity_matrix(side, snapshot, camera.old()))
                .map_or(v.float("dof.focus_distance"), |(target, cam)| {
                    (target.w_axis - cam.w_axis)
                        .dot(cam.z_axis.normalize())
                        .abs()
                });
            let k = 0.5 * lens / v.float("dof.aperture_fstop")
                * (lens / (focus - lens)).abs()
                * (2. * project.half.x / sensor);
            ((focus / w - 1.) * k).abs()
        } else {
            0.
        };
        if center.is_finite() && factor.is_finite() {
            result.push(Effect {
                record,
                center,
                factor,
                coc,
            });
        }
    }
    result
}

fn opacity(reveal: Vec3) -> f32 {
    (1. - reveal.element_sum() * 0.333334).clamp(0., 1.)
}
fn weighted(a: &mut Composite, p: Composite, w: f32) {
    a.color += p.color * w;
    a.reveal += p.reveal * w;
    if w > 0. {
        a.z = a.z.min(p.z);
    }
}
fn mean(reveal: Vec3) -> f32 {
    1. - opacity(reveal)
}
fn empty_sum() -> Composite {
    Composite {
        reveal: Vec3::ZERO,
        ..Composite::default()
    }
}

struct Plane<'a> {
    pixels: &'a [Composite],
    size: [usize; 2],
}
impl Plane<'_> {
    fn get(&self, x: usize, y: usize) -> Composite {
        self.pixels[(self.size[1] - 1 - y) * self.size[0] + x]
    }
    fn contains(&self, p: Vec2) -> bool {
        p.is_finite()
            && p.x >= 0.
            && p.y >= 0.
            && p.x < self.size[0] as f32
            && p.y < self.size[1] as f32
    }
    fn sample(&self, p: Vec2, linear: bool) -> Composite {
        if !p.is_finite() {
            return Composite::default();
        }
        let x = |x: f32| x.clamp(0., (self.size[0] - 1) as f32) as usize;
        let y = |y: f32| y.clamp(0., (self.size[1] - 1) as f32) as usize;
        if !linear {
            return self.get(x(p.x.floor()), y(p.y.floor()));
        }
        let s = p - Vec2::splat(0.5);
        let b = s.floor();
        let f = s - b;
        let mut out = empty_sum();
        for (dx, wx) in [(0., 1. - f.x), (1., f.x)] {
            for (dy, wy) in [(0., 1. - f.y), (1., f.y)] {
                weighted(&mut out, self.get(x(b.x + dx), y(b.y + dy)), wx * wy);
            }
        }
        out
    }
}
fn pass(
    pixels: &mut Vec<Composite>,
    scratch: &mut Vec<Composite>,
    size: [usize; 2],
    sample: impl Fn(&Plane<'_>, Vec2, Composite) -> Composite,
) {
    let src = Plane { pixels, size };
    for (i, out) in scratch.iter_mut().enumerate() {
        let p = Vec2::new(
            (i % size[0]) as f32 + 0.5,
            (size[1] - 1 - i / size[0]) as f32 + 0.5,
        );
        *out = sample(&src, p, src.pixels[i]);
    }
    std::mem::swap(pixels, scratch);
}
fn kernel(n: i64, r: f32, gaussian: bool) -> Vec<(f32, f32)> {
    let count = n.min(r as i64).clamp(1, 256) as i32;
    let mut out = (-count..=count)
        .map(|i| {
            let x = i as f32 / count as f32;
            (
                x,
                if gaussian {
                    (-x * x / (2. * 0.35 * 0.35)).exp()
                } else {
                    1.
                },
            )
        })
        .collect::<Vec<_>>();
    let sum = out.iter().map(|&(_, w)| w).sum::<f32>();
    for (_, w) in &mut out {
        *w /= sum;
    }
    out
}
fn blur(
    src: &Plane<'_>,
    p: Vec2,
    dir: Vec2,
    weights: &[(f32, f32)],
    sample: impl Fn(&Plane<'_>, Vec2) -> Composite,
) -> Composite {
    let mut out = empty_sum();
    for &(x, w) in weights {
        weighted(&mut out, sample(src, p + dir * x), w);
    }
    out
}
fn rot(a: f32) -> glam::Mat2 {
    glam::Mat2::from_angle(a)
}
fn ints(v: Value<'_>, name: &str) -> Vec2 {
    let mut a = v
        .field(name)
        .map(|f| f.bytes().as_chunks::<4>().0.iter())
        .into_iter()
        .flatten();
    Vec2::from_array(std::array::from_fn(|_| {
        a.next().map_or(0., |x| i32::from_le_bytes(*x) as f32)
    }))
}
fn wave(v: Value<'_>, factor: f32, angle: f32) -> impl Fn(Vec2) -> Vec2 + use<> {
    let direction = rot(angle)
        * if v.int("orientation") == 0 {
            Vec2::X
        } else {
            Vec2::Y
        };
    let period = (v.float("period").max(1e-8) * factor).max(1e-8);
    let amplitude = Vec2::new(direction.y, -direction.x) * (v.float("amplitude") * factor);
    let phase = v.float("phase");
    move |p| amplitude * (p.dot(direction) / period + phase).sin()
}
fn blend(p: &mut Composite, c: Vec4, coverage: f32, mode: i64) {
    let alpha = c.w * coverage;
    let rgb = c.truncate();
    match mode {
        1 => {
            let k = Vec3::splat(0.5).lerp(rgb, alpha) * 2.;
            let m = k.min(Vec3::splat(2.) - k);
            p.color = p.color * m + (k - 1.).max(Vec3::ZERO);
            p.reveal = p.reveal * m + (k - 1.).max(Vec3::ZERO);
        }
        2 => p.color += rgb * alpha,
        3 => p.color -= rgb * alpha,
        4 | 5 => {
            let k = if mode == 4 {
                Vec3::splat(1. - alpha) + rgb * coverage
            } else {
                (Vec3::ONE - rgb * alpha).max(Vec3::splat(1e-6)).recip()
            };
            p.color *= k;
            p.reveal *= k;
        }
        _ => {
            p.color = rgb * coverage + p.color * (1. - alpha);
            p.reveal *= 1. - alpha;
        }
    }
}

pub(super) fn apply(pixels: &mut Vec<Composite>, size: [usize; 2], effects: &[Effect<'_>]) {
    let mut scratch = vec![Composite::default(); pixels.len()];
    for &Effect {
        record: v,
        center,
        factor,
        coc,
    } in effects
    {
        let mode = v.int("mode");
        let flags = v.int("flag");
        let count = v.int("samples");
        let nearest = |s: &Plane<'_>, p| s.sample(p, false);
        let linear = |s: &Plane<'_>, p| s.sample(p, true);
        match v.ty() {
            "ColorizeShaderFxData" => {
                let f = v.float("factor");
                let low = vec4(v, "low_color").truncate();
                let high = vec4(v, "high_color").truncate();
                let sepia = glam::Mat3::from_cols(
                    Vec3::new(0.393, 0.349, 0.272),
                    Vec3::new(0.769, 0.686, 0.534),
                    Vec3::new(0.189, 0.168, 0.131),
                );
                for p in &mut *pixels {
                    let l = p.color.dot(Vec3::new(0.2126, 0.7152, 0.723));
                    p.color = match mode {
                        0 => p.color.lerp(Vec3::splat(l), f),
                        1 => p.color.lerp(sepia * p.color, f),
                        2 => l * if l <= f { low } else { high },
                        3 => p.color.lerp(l * low, f),
                        _ => {
                            p.reveal = Vec3::ONE.lerp(p.reveal, f);
                            p.color * f
                        }
                    };
                }
            }
            "FlipShaderFxData" => {
                let dim = Vec2::new(size[0] as f32, size[1] as f32);
                if flags & 3 != 0 {
                    pass(pixels, &mut scratch, size, |src, p, _| {
                        nearest(
                            src,
                            Vec2::new(
                                if flags & 1 != 0 { dim.x - p.x } else { p.x },
                                if flags & 2 != 0 { dim.y - p.y } else { p.y },
                            ),
                        )
                    });
                }
            }
            "WaveShaderFxData" => {
                let w = wave(v, factor, 0.);
                pass(pixels, &mut scratch, size, |s, p, _| {
                    linear(s, p + w(p - center))
                });
            }
            "SwirlShaderFxData" => {
                let radius = v.int("radius") as f32 * factor;
                if radius >= 1. {
                    pass(pixels, &mut scratch, size, |s, p, orig| {
                        let d = p - center;
                        let f = (1. - d.length() / radius).max(0.);
                        if f == 0. {
                            orig
                        } else {
                            linear(s, center + rot(-v.float("angle") * f * f) * d)
                        }
                    });
                }
            }
            "BlurShaderFxData" => {
                let raw = Vec2::from_array(v.floats("radius"));
                if count == 0 || raw == Vec2::ZERO {
                    continue;
                }
                let r = if flags & 1 != 0 {
                    Vec2::splat(coc)
                } else {
                    raw * factor
                };
                for dir in [Vec2::X, Vec2::Y] {
                    let radius = r.dot(dir);
                    if radius > 0. {
                        let weights = kernel(count, radius, true);
                        let d = rot(v.float("rotation")) * dir * radius;
                        pass(pixels, &mut scratch, size, |s, p, _| {
                            blur(s, p, d, &weights, linear)
                        });
                    }
                }
            }
            "PixelShaderFxData" => {
                let steps = ints(v, "size") * factor;
                let origin = center - steps * 0.5;
                let mut grid = origin;
                for dir in [Vec2::X, Vec2::Y] {
                    let step = steps.dot(dir);
                    if step <= 1. {
                        continue;
                    }
                    if dir == Vec2::Y && steps.x <= 1. {
                        grid = Vec2::ZERO;
                    }
                    let n = if flags & 1 != 0 {
                        0
                    } else if step > 3. {
                        2
                    } else {
                        1
                    };
                    let w = 1. / (2 * n + 1) as f32;
                    pass(pixels, &mut scratch, size, |s, p, _| {
                        let a = (p - grid).dot(dir);
                        let p = p + dir * ((a / step).floor().mul_add(step, 0.5 * step) - a);
                        let mut out = empty_sum();
                        for j in -n..=n {
                            weighted(
                                &mut out,
                                s.sample(
                                    p + dir * (j as f32 * step * 0.5 / (n + 1) as f32),
                                    n != 0,
                                ),
                                w,
                            );
                        }
                        out
                    });
                }
            }
            "RimShaderFxData" | "ShadowShaderFxData" => {
                let rim = v.ty() == "RimShaderFxData";
                let radius = ints(v, "blur") * factor;
                let offset = ints(v, "offset") * factor;
                let wx = kernel(count, radius.x, true);
                let wy = kernel(count, radius.y, true);
                let angle = v.float("rotation");
                let mask_color = Vec3::from_array(v.floats("mask_rgb"));
                let color = if rim {
                    Vec3::from_array(v.floats("rim_rgb")).extend(1.)
                } else {
                    vec4(v, "shadow_rgba")
                };
                let inv_scale = Vec2::from_array(v.floats("scale")).recip();
                let w = wave(v, factor, angle);
                let mut blurred = vec![Composite::default(); pixels.len()];
                let src = Plane { pixels, size };
                for (i, dst) in blurred.iter_mut().enumerate() {
                    let p = Vec2::new(
                        (i % size[0]) as f32 + 0.5,
                        (size[1] - 1 - i / size[0]) as f32 + 0.5,
                    );
                    let uv = if rim {
                        p + offset
                    } else {
                        center + (rot(angle) * (p - center) - offset) * inv_scale
                    };
                    *dst = blur(&src, uv, Vec2::X * radius.x, &wx, |s, p| {
                        let p = if !rim && flags & 2 != 0 {
                            p + w(p - center)
                        } else {
                            p
                        };
                        if s.contains(p) {
                            linear(s, p)
                        } else {
                            Composite {
                                reveal: Vec3::splat(if rim { 0. } else { 1. }),
                                ..Composite::default()
                            }
                        }
                    });
                }
                let src = Plane {
                    pixels: &blurred,
                    size,
                };
                for (i, p) in pixels.iter_mut().enumerate() {
                    let pos = Vec2::new(
                        (i % size[0]) as f32 + 0.5,
                        (size[1] - 1 - i / size[0]) as f32 + 0.5,
                    );
                    let shadow = blur(&src, pos, rot(-angle) * Vec2::Y * radius.y, &wy, |s, p| {
                        if s.contains(p) {
                            linear(s, p)
                        } else {
                            Composite {
                                reveal: Vec3::splat(if rim { 0. } else { 1. }),
                                ..Composite::default()
                            }
                        }
                    });
                    if rim {
                        let mask = if (p.color - mask_color).abs().max_element() < 0.05 {
                            0.
                        } else {
                            opacity(p.reveal)
                        };
                        blend(p, color, mean(shadow.reveal) * mask, mode);
                    } else {
                        let a = opacity(shadow.reveal) * mean(p.reveal) * color.w;
                        if a > 0. {
                            p.z = p.z.min(shadow.z);
                            blend(p, color.truncate().extend(1.), a, 0);
                        }
                    }
                }
            }
            "GlowShaderFxData" => {
                let radius = Vec2::from_array(v.floats("blur"));
                let gauss = kernel(count, radius.x, true);
                let angle = rot(v.float("rotation"));
                let threshold = v.float("threshold");
                let select = Vec3::from_array(v.floats("select_color"));
                let color = vec4(v, "glow_color");
                let mut blurred = vec![Composite::default(); pixels.len()];
                let src = Plane { pixels, size };
                for (i, dst) in blurred.iter_mut().enumerate() {
                    let p = Vec2::new(
                        (i % size[0]) as f32 + 0.5,
                        (size[1] - 1 - i / size[0]) as f32 + 0.5,
                    );
                    *dst = blur(&src, p, angle * Vec2::X * radius.x, &gauss, |s, p| {
                        let mut c = linear(s, p);
                        if if mode == 0 {
                            c.color.element_sum() / 3. < threshold
                        } else {
                            (c.color - select).abs().max_element() > threshold
                        } {
                            return Composite::default();
                        }
                        c.color *= color.truncate();
                        c
                    });
                }
                let src = Plane {
                    pixels: &blurred,
                    size,
                };
                for (i, p) in pixels.iter_mut().enumerate() {
                    let pos = Vec2::new(
                        (i % size[0]) as f32 + 0.5,
                        (size[1] - 1 - i / size[0]) as f32 + 0.5,
                    );
                    let glow = blur(&src, pos, angle * Vec2::Y * radius.y, &gauss, linear);
                    let a = opacity(glow.reveal);
                    let opacity = color.w * if flags & 1 != 0 { mean(p.reveal) } else { 1. };
                    if a > 0. || glow.color != Vec3::ZERO {
                        p.z = p.z.min(glow.z);
                        blend(p, glow.color.extend(a), opacity, v.int("blend_mode"));
                    }
                }
            }
            _ => unreachable!("verified effect type"),
        }
    }
}

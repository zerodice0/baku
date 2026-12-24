//! Blender 5.3 sequencer: colors in the working space, premultiplied alpha.
use super::*;
use ba_anim::action::{self, Values};
use ba_blend::Value as Record;
use ba_core::dom::vse::{bounds, fps, name, record_type, source_frame};
use std::collections::HashSet;
use std::sync::Arc;

mod color;
mod mask;
mod sound;
mod space;
use space::Space;
#[cfg(test)]
mod tests;
mod text;
pub(super) use sound::mix;

type Pixel = [f32; 4];
#[derive(Clone)]
struct Raster {
    w: usize,
    h: usize,
    pixels: Arc<Vec<Pixel>>,
    float: bool,
}
impl Raster {
    fn filled(w: usize, h: usize, p: Pixel) -> Self {
        Self {
            w,
            h,
            pixels: Arc::new(vec![p; w * h]),
            float: false,
        }
    }
    fn map(mut self, f: impl FnMut(&mut Pixel)) -> Self {
        self.pixels_mut().iter_mut().for_each(f);
        self
    }
    fn pixels_mut(&mut self) -> &mut Vec<Pixel> {
        Arc::make_mut(&mut self.pixels)
    }
    fn get(&self, x: i32, y: i32) -> Pixel {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            self.pixels[y as usize * self.w + x as usize]
        } else {
            [0.; 4]
        }
    }
}

pub(super) fn enabled(e: &NativeEngine) -> bool {
    e.active_scene()
        .ok()
        .and_then(|h| e.value(h).ok())
        .is_some_and(|s| {
            s.int("r.scemode") & 1 != 0
                && s.follow("ed").is_some_and(|d| d.ptr("seqbase.first") != 0)
        })
}

fn scene_action(scene: Record<'_>, frame: f32) -> Values {
    let Some(data) = action::anim_data(scene) else {
        return Values::new();
    };
    let actions = scene
        .file()
        .ids("AC")
        .filter(|a| {
            a.old() == data.action
                || data
                    .tracks
                    .iter()
                    .any(|t| t.strips.iter().any(|s| s.action == a.old()))
        })
        .filter_map(ba_blend::rig::action)
        .collect::<Vec<_>>();
    if actions.is_empty() {
        return Values::new();
    }
    let stacks = ba_anim::fmodifier::stacks(scene.file(), &actions);
    action::evaluate_with(&data, &actions, frame, &Values::new(), &stacks).unwrap_or_default()
}
fn strip_path(s: Record<'_>) -> String {
    format!(
        "sequence_editor.strips_all[{}]",
        serde_json::to_string(name(s)).unwrap()
    )
}
fn sampled(values: &Values, path: &str, index: i32, default: f32) -> f32 {
    values
        .get(&(path.to_owned(), index))
        .or_else(|| {
            if index == 0 {
                values.get(&(path.to_owned(), -1))
            } else {
                None
            }
        })
        .copied()
        .filter(|x| x.is_finite())
        .unwrap_or(default)
}
fn scalar(values: &Values, path: &str, sdna: Record<'_>, field: &str) -> f32 {
    sampled(values, path, 0, sdna.float(field))
}

pub(super) fn render(
    eng: &mut NativeEngine,
    frame: i32,
    w: u32,
    h: u32,
    samples: i32,
    device: Option<&str>,
    export: bool,
) -> Result<passes::Products, CommandError> {
    if usize::try_from(u64::from(w) * u64::from(h))
        .ok()
        .is_none_or(|n| n > 64 * 1024 * 1024)
    {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "Sequencer raster exceeds pixel limit",
        ));
    }
    let start = Instant::now();
    let doc = eng.checkpoint();
    let scene = doc
        .document()
        .get(eng.active_scene().map_err(render_err)?.old())
        .ok_or_else(|| CommandError::new(ErrorCode::InvalidState, "Missing sequencer scene"))?;
    let ed = scene
        .follow("ed")
        .ok_or_else(|| CommandError::new(ErrorCode::InvalidState, "Missing sequence editor"))?;
    let frames = scene_action(scene, frame as f32);
    let mut cx = Context {
        eng,
        scene,
        w: w as usize,
        h: h as usize,
        samples,
        device,
        scene_chain: vec![scene.old()],
        evaluating: HashSet::new(),
        blend_path: PathBuf::from(
            doc.document()
                .ids("GLOB")
                .next()
                .map_or("", |g| g.string("filename")),
        ),
        space: Space::scene(scene),
        warned: HashSet::new(),
    };
    if !cx.eng.file_path().is_empty() {
        cx.blend_path = PathBuf::from(cx.eng.file_path());
    }
    let space = scene.string("sequencer_colorspace_settings.name");
    if !space.is_empty() && Space::by_name(space).is_none() {
        passes::warn(format!(
            "Scene '{}': sequencer color space '{space}' is not supported",
            scene.id_name()
        ));
    }
    if export {
        passes::warn(format!(
            "Scene '{}': sequencer renders only the Combined pass",
            scene.id_name()
        ));
    }
    let image = cx.stack(ed, frame as f64, i64::MAX, &frames, 0);
    let (display, _) = scene_display_view(cx.eng);
    let rgba = Vec::new();
    let linear = Arc::unwrap_or_clone(cx.space.convert(image, Space::LINEAR).pixels);
    let ms = start.elapsed().as_secs_f64() * 1000.;
    let mut out = RenderOutput {
        width: w,
        height: h,
        rgba,
        depth: Vec::new(),
        linear,
        frame,
        revision: cx.eng.snapshot().revision(),
        samples: 0,
        render_ms: ms,
        elapsed_ms: ms,
        engine: "sequencer".into(),
    };
    display_linear(&mut out, &display);
    Ok(passes::Products::sequencer(out, export))
}

struct Context<'a, 'b> {
    eng: &'a mut NativeEngine,
    scene: Record<'b>,
    w: usize,
    h: usize,
    samples: i32,
    device: Option<&'a str>,
    scene_chain: Vec<u64>,
    evaluating: HashSet<(u64, u64)>,
    blend_path: PathBuf,
    space: Space,
    warned: HashSet<String>,
}
impl<'b> Context<'_, 'b> {
    fn blank(&self) -> Raster {
        Raster::filled(self.w, self.h, [0.; 4])
    }
    fn warn(&mut self, s: Record<'_>, feature: &str) {
        let msg = format!(
            "Scene '{}' strip '{}': {feature}",
            self.scene.id_name(),
            name(s)
        );
        if self.warned.insert(msg.clone()) {
            passes::warn(msg);
        }
    }
    fn stack(
        &mut self,
        parent: Record<'b>,
        t: f64,
        max: i64,
        keys: &Values,
        depth: usize,
    ) -> Raster {
        if depth > 64 || super::super::jobs::is_cancelled() {
            return self.blank();
        }
        let rate = fps(self.scene);
        let muted = parent
            .list("channels")
            .filter(|c| c.int("flag") & 2 != 0)
            .map(|c| c.int("index"))
            .collect::<HashSet<_>>();
        let mut rows = parent
            .list("seqbase")
            .filter(|s| {
                record_type(*s) == "Strip"
                    && !matches!(s.int("type"), 4 | 5)
                    && s.int("flag") & 32 == 0
                    && s.int("channel") <= max
                    && !muted.contains(&s.int("channel"))
                    && {
                        let [a, b] = bounds(*s, rate);
                        t >= f64::from(a) && t < f64::from(b)
                    }
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|s| s.int("channel"));
        let consumed = rows
            .iter()
            .flat_map(|s| {
                [s.ptr("input1"), s.ptr("input2")]
                    .into_iter()
                    .filter_map(move |p| (p != 0).then_some((p, s.int("channel"))))
            })
            .collect::<Vec<_>>();
        let replace = rows
            .iter()
            .rev()
            .find(|s| s.int("blend_mode") == 0)
            .map_or(i64::MIN, |s| s.int("channel"));
        let mut out: Option<Raster> = None;
        for s in rows {
            let ch = s.int("channel");
            if ch < replace
                || (s.ptr("input1") == 0
                    && s.ptr("input2") == 0
                    && consumed.iter().any(|&(p, c)| p == s.old() && c > ch)
                    && !consumed.iter().any(|&(p, c)| p == s.old() && c <= ch))
            {
                continue;
            }
            let path = strip_path(s);
            let factor = sampled(
                keys,
                &format!("{path}.blend_alpha"),
                0,
                s.float("blend_opacity") / 100.0,
            )
            .clamp(0., 1.);
            let ty = s.int("type");
            let mode = s.int("blend_mode");
            let draw = if ty == 31 {
                let Some(previous) = &out else {
                    continue;
                };
                self.preprocess(s, previous.clone(), parent, t, keys, &path, depth)
            } else {
                self.strip(parent, s, t, keys, depth + 1)
            };
            out = Some(match out {
                None => draw,
                Some(_) if mode == 0 => draw,
                Some(prev) => color::blend(prev, draw, mode, factor),
            });
        }
        out.unwrap_or_else(|| self.blank())
    }
    fn strip(
        &mut self,
        parent: Record<'b>,
        s: Record<'b>,
        t: f64,
        keys: &Values,
        depth: usize,
    ) -> Raster {
        if depth > 64
            || !self.evaluating.insert((self.scene.old(), s.old()))
            || super::super::jobs::is_cancelled()
        {
            self.warn(s, "cyclic or excessive strip nesting");
            return self.blank();
        }
        let ty = s.int("type");
        let source = source_frame(s, fps(self.scene), t);
        let path = strip_path(s);
        let data = s.follow("effectdata");
        let inputs = [s.follow("input1"), s.follow("input2")];
        let [l, r] = bounds(s, fps(self.scene));
        let factor = if s.int("flag") & (1 << 22) != 0 {
            if matches!(ty, 8 | 13 | 25) {
                ((t - f64::from(l)) / f64::from((r - l).max(1))).clamp(0.0, 1.0) as f32
            } else {
                1.0
            }
        } else {
            scalar(keys, &format!("{path}.effect_fader"), s, "effect_fader").clamp(0., 1.)
        };
        // Don't hide missing media/effects by falling through to the 3D scene.
        let mut result = match ty {
            0 | 3 | 6 => match self.media(s, source) {
                Ok(p) => p,
                Err(e) => {
                    self.warn(s, &format!("media: {e:#}"));
                    self.blank()
                }
            },
            1 => self.stack(s, t, i64::MAX, keys, depth + 1),
            2 => self.scene_strip(s, source, depth),
            7 => {
                if let Some(id) = s.follow("mask") {
                    let float = s.int("flag") & (1 << 13) != 0;
                    let (image, unsupported) =
                        mask::render(id, self.w, self.h, source as f32, float);
                    for feature in unsupported.names() {
                        self.warn(
                            s,
                            &format!(
                                "mask '{}' {feature} are preserved but not evaluated",
                                id.id_name()
                            ),
                        );
                    }
                    let input = if float { Space::LINEAR } else { Space::SRGB };
                    input.convert(image, self.space)
                } else {
                    self.warn(s, "mask ID is missing");
                    self.blank()
                }
            }
            16 => {
                let a = inputs[0].map(|x| self.strip(parent, x, t, keys, depth + 1));
                let b = inputs[1].map(|x| self.strip(parent, x, t, keys, depth + 1));
                if let Some(tree) = data.and_then(|d| d.follow("node_group")) {
                    self.composite(
                        s,
                        tree,
                        [a.as_ref(), b.as_ref()],
                        Some(factor),
                        [self.w, self.h],
                    )
                    .unwrap_or_else(|| self.blank())
                } else {
                    self.warn(s, "compositor strip has no node group");
                    self.blank()
                }
            }
            8..=15 | 25 | 42 => {
                let a = inputs[0]
                    .map(|x| self.strip(parent, x, t, keys, depth + 1))
                    .unwrap_or_else(|| self.blank());
                let b = inputs[1]
                    .map(|x| self.strip(parent, x, t, keys, depth + 1))
                    .unwrap_or_else(|| self.blank());
                match ty {
                    25 => color::wipe(a, b, factor, data),
                    42 => color::blend(
                        a,
                        b,
                        data.map_or(49, |d| d.int("blend_effect")),
                        data.map_or(1.0, |d| {
                            scalar(keys, &format!("{path}.factor"), d, "factor")
                        }),
                    ),
                    11 | 12 | 15 => color::blend(b, a, ty, factor),
                    _ => color::blend(a, b, ty, factor),
                }
            }
            26 | 27 | 40 => {
                let mut image = inputs[0]
                    .map(|a| self.strip(parent, a, t, keys, depth + 1))
                    .unwrap_or_else(|| self.blank());
                if let Some(d) = data {
                    match ty {
                        26 => image = color::glow(image, d, factor, self.scale()),
                        27 => {
                            image = transformed(
                                image,
                                self.w,
                                self.h,
                                [d.float("ScalexIni"), d.float("ScaleyIni")],
                                [d.float("xIni"), d.float("yIni")],
                                d.float("rotIni"),
                                [0.5; 2],
                                [0; 4],
                                d.int("interpolation"),
                                1.,
                                [false; 2],
                            );
                        }
                        _ => {
                            image = color::blur(
                                image,
                                scalar(keys, &format!("{path}.size_x"), d, "size_x") * self.scale(),
                                scalar(keys, &format!("{path}.size_y"), d, "size_y") * self.scale(),
                            );
                        }
                    }
                }
                image
            }
            28 => {
                let mut c = data.map_or([0.5; 3], |d| d.floats::<3>("col"));
                for (i, x) in c.iter_mut().enumerate() {
                    *x = sampled(keys, &format!("{path}.color"), i as i32, *x);
                }
                let c = c.map(|v| f32::from(color::byte(v)) / 255.);
                let p = Space::SRGB.processor(self.space)([c[0], c[1], c[2], 1.]);
                let mut image = Raster::filled(self.w, self.h, p);
                image.float = self.space != Space::SRGB;
                image
            }
            29 => {
                let Some(a) = inputs[0] else {
                    self.evaluating.remove(&(self.scene.old(), s.old()));
                    return self.blank();
                };
                let [begin, end] = bounds(a, fps(self.scene));
                let offset = t - f64::from(l);
                let pos = match data.map_or(0, |d| d.int("speed_control_type")) {
                    1 => {
                        offset
                            * f64::from(data.map_or(1., |d| {
                                scalar(keys, &format!("{path}.speed_factor"), d, "speed_fader")
                            }))
                    }
                    2 => {
                        f64::from(end - begin)
                            * f64::from(data.map_or(1., |d| {
                                scalar(
                                    keys,
                                    &format!("{path}.speed_length"),
                                    d,
                                    "speed_fader_length",
                                )
                            }))
                            / 100.
                    }
                    3 => f64::from(data.map_or(0., |d| {
                        scalar(
                            keys,
                            &format!("{path}.speed_frame_number"),
                            d,
                            "speed_fader_frame_number",
                        )
                    })),
                    _ => offset * f64::from(end - begin) / f64::from((r - l).max(1)),
                }
                .clamp(0., f64::from((end - begin - 1).max(0)));
                let time = f64::from(begin) + pos;
                let first = self.strip(parent, a, time.floor(), keys, depth + 1);
                if data.is_some_and(|d| d.int("flags") & 8 != 0) && time.fract() > 0.0 {
                    let second = self.strip(
                        parent,
                        a,
                        time.ceil().min(f64::from(end - 1)),
                        keys,
                        depth + 1,
                    );
                    color::blend(first, second, 8, time.fract() as f32)
                } else {
                    first
                }
            }
            30 => {
                let ch = s.int("multicam_source");
                if ch > 0 && ch < s.int("channel") {
                    self.stack(parent, t, ch, keys, depth + 1)
                } else {
                    self.blank()
                }
            }
            31 => self.stack(parent, t, s.int("channel") - 1, keys, depth + 1),
            41 => {
                if let Some(d) = data {
                    match text::render(d, self.w, self.h, self.scale(), &self.blend_path) {
                        Ok(p) => Space::SRGB.convert(p, self.space),
                        Err(e) => {
                            self.warn(s, &format!("text: {e:#}"));
                            self.blank()
                        }
                    }
                } else {
                    self.blank()
                }
            }
            _ => {
                self.warn(
                    s,
                    &format!("strip type {ty} is preserved but not evaluated"),
                );
                self.blank()
            }
        };
        result = self.preprocess(s, result, parent, t, keys, &path, depth);
        self.evaluating.remove(&(self.scene.old(), s.old()));
        result
    }
    fn scale(&self) -> f32 {
        let w = self.scene.int("r.xsch").max(1) as f32;
        self.w as f32 / w
    }
    fn media(&mut self, s: Record<'_>, source: f64) -> anyhow::Result<Raster> {
        use anyhow::{Context as _, ensure};
        let ty = s.int("type");
        let idx = source.round().max(0.) as usize;
        let (path, space) = if ty == 6 {
            let clip = s.follow("clip").context("missing movie clip")?;
            (
                media_path(&self.blend_path, clip.string("filepath")),
                "sRGB",
            )
        } else {
            let d = s.follow("data").context("missing strip data")?;
            let count = d.int("stripdata_num").clamp(1, 16384) as usize;
            let elem = d
                .array("stripdata")
                .nth(if ty == 0 { idx.min(count - 1) } else { 0 })
                .context("missing strip element")?;
            (
                media_path(
                    &self.blend_path,
                    &format!("{}{}", d.string("dirpath"), elem.string("filename")),
                ),
                d.string("colorspace_settings.name"),
            )
        };
        ensure!(path.is_file(), "file '{}' is missing", path.display());
        if s.int("flag") & (1 << 15) != 0 {
            self.warn(s, "proxy preference preserved; rendering original media");
        }
        if s.int("streamindex") != 0 {
            self.warn(s, "non-default video stream selection is not supported");
        }
        if s.int("flag") & (1 << 4) != 0 && ty != 0 {
            self.warn(s, "movie deinterlacing is not supported");
        }
        let raster = if ty != 0 {
            let image = ba_edit::codec::movie_frame(&path, idx.try_into()?)?;
            let (w, h) = image.dimensions();
            let pixels = image
                .as_raw()
                .chunks_exact(3)
                .map(|rgb| {
                    [
                        f32::from(rgb[0]) / 255.,
                        f32::from(rgb[1]) / 255.,
                        f32::from(rgb[2]) / 255.,
                        1.,
                    ]
                })
                .collect();
            Raster {
                w: w as usize,
                h: h as usize,
                pixels: Arc::new(pixels),
                float: false,
            }
        } else {
            let mut reader = image::ImageReader::open(&path)?.with_guessed_format()?;
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(256 << 20);
            limits.max_image_width = Some(16384);
            limits.max_image_height = Some(16384);
            reader.limits(limits);
            let img = reader.decode()?;
            let (w, h) = (img.width() as usize, img.height() as usize);
            ensure!(w * h <= 64 * 1024 * 1024, "image strip is too large");
            let float = matches!(
                img.color(),
                image::ColorType::Rgb32F | image::ColorType::Rgba32F
            );
            let img = img.into_rgba32f().into_raw();
            let premul = s.int("alpha_mode") == 1;
            let mut pixels = Vec::with_capacity(w * h);
            for p in img.chunks_exact(4) {
                pixels.push(if premul {
                    [p[0], p[1], p[2], p[3]]
                } else {
                    [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]]
                });
            }
            Raster {
                w,
                h,
                pixels: Arc::new(pixels),
                float,
            }
        };
        let from = match space {
            "Non-Color" | "Raw" => return Ok(raster),
            "" if raster.float => Space::LINEAR,
            "" => Space::SRGB,
            name => Space::by_name(name).unwrap_or_else(|| {
                self.warn(s, &format!("input color space '{name}' is not supported"));
                if raster.float {
                    Space::LINEAR
                } else {
                    Space::SRGB
                }
            }),
        };
        Ok(from.convert(raster, self.space))
    }
    fn composite(
        &mut self,
        s: Record<'b>,
        tree: Record<'b>,
        sources: [Option<&Raster>; 2],
        factor: Option<f32>,
        [w, h]: [usize; 2],
    ) -> Option<Raster> {
        let linear = sources.map(|src| src.map(|r| self.space.convert(r.clone(), Space::LINEAR)));
        let planes = [
            linear[0].as_ref().map(|r| r.pixels.as_slice()),
            linear[1].as_ref().map(|r| r.pixels.as_slice()),
        ];
        match super::compositor::strip_group(
            self.eng, self.scene, tree, w as u32, h as u32, planes, factor,
        ) {
            Ok(out) => Some(Space::LINEAR.convert(
                Raster {
                    w,
                    h,
                    pixels: Arc::new(out.pixels),
                    float: true,
                },
                self.space,
            )),
            Err(e) => {
                self.warn(
                    s,
                    &format!("compositor group '{}': {}", tree.id_name(), e.message),
                );
                None
            }
        }
    }
    fn preprocess(
        &mut self,
        s: Record<'b>,
        mut raster: Raster,
        parent: Record<'b>,
        t: f64,
        keys: &Values,
        path: &str,
        depth: usize,
    ) -> Raster {
        let flags = s.int("flag");
        let sat = scalar(keys, &format!("{path}.color_saturation"), s, "sat");
        let mut gain = scalar(keys, &format!("{path}.color_multiply"), s, "mul");
        raster.float |= flags & (1 << 13) != 0;
        if s.int("blend_mode") == 0 {
            gain *= sampled(
                keys,
                &format!("{path}.blend_alpha"),
                0,
                s.float("blend_opacity") / 100.0,
            );
        }
        if sat != 1.0 || gain != 1.0 {
            raster = raster.map(|p| {
                let l = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                for c in &mut p[..3] {
                    *c = (l + (*c - l) * sat) * gain;
                }
                if flags & (1 << 21) != 0 {
                    p[3] *= gain;
                }
            });
        }
        let data = s.follow("data");
        let (scale, offset, rotation, origin, filter) =
            if let Some(tr) = data.and_then(|d| d.follow("transform")) {
                let f = |prop, sdna| scalar(keys, &format!("{path}.transform.{prop}"), tr, sdna);
                (
                    [f("scale_x", "scale_x"), f("scale_y", "scale_y")],
                    [
                        f("offset_x", "xofs") * self.scale(),
                        f("offset_y", "yofs") * self.scale(),
                    ],
                    f("rotation", "rotation"),
                    tr.floats::<2>("origin"),
                    tr.int("filter"),
                )
            } else {
                ([1.; 2], [0.; 2], 0., [0.5; 2], -1)
            };
        let proxy_scale = if matches!(s.int("type"), 0 | 3 | 6) {
            self.scale()
        } else {
            1.0
        };
        for modifier in s.list("modifiers") {
            let flag = modifier.int("modifier.flag");
            let kind = modifier.int("modifier.type");
            if flag & 1 != 0 {
                continue;
            }
            let mask =
                if modifier.int("modifier.mask_input_type") == 1 {
                    modifier.follow("modifier.mask_id").map(|id| {
                        let offset = if modifier.int("modifier.mask_time") == 0 {
                            s.float("start")
                        } else {
                            id.int("sfra") as f32
                        };
                        let (m, unsupported) =
                            mask::render(id, self.w, self.h, t as f32 - offset, false);
                        for feature in unsupported.names() {
                            self.warn(s, &format!(
                            "modifier '{}' mask '{}' {feature} are preserved but not evaluated",
                            modifier.string("modifier.name"),id.id_name()
                        ));
                        }
                        m
                    })
                } else {
                    modifier
                        .follow("modifier.mask_strip")
                        .map(|m| self.strip(parent, m, t, keys, depth + 1))
                };
            let mask = mask.map(|m| {
                mask::for_strip(
                    m,
                    [raster.w, raster.h],
                    scale,
                    offset,
                    rotation,
                    origin,
                    proxy_scale,
                )
            });
            let mask = mask.as_ref();
            if kind == 9 {
                if let Some(tree) = modifier.follow("node_group") {
                    if let Some(out) =
                        self.composite(s, tree, [Some(&raster), mask], None, [raster.w, raster.h])
                    {
                        raster = out;
                    }
                } else {
                    self.warn(
                        s,
                        &format!(
                            "modifier '{}' has no compositor group",
                            modifier.string("modifier.name")
                        ),
                    );
                }
            } else if !color::modifier(&mut raster, modifier, kind, mask, self.space) {
                self.warn(
                    s,
                    &format!(
                        "modifier '{}' ({}) is preserved but not evaluated",
                        modifier.string("modifier.name"),
                        modifier.ty()
                    ),
                );
            }
        }
        let crop = data.and_then(|d| d.follow("crop")).map_or([0; 4], |c| {
            [
                c.int("left") as i32,
                c.int("right") as i32,
                c.int("bottom") as i32,
                c.int("top") as i32,
            ]
        });
        transformed(
            raster,
            self.w,
            self.h,
            scale,
            offset,
            rotation,
            origin,
            crop,
            filter,
            proxy_scale,
            [flags & (1 << 11) != 0, flags & (1 << 12) != 0],
        )
    }
    fn scene_strip(&mut self, s: Record<'b>, source: f64, depth: usize) -> Raster {
        let Some(target) = s.follow("scene") else {
            self.warn(s, "source scene is not available");
            return self.blank();
        };
        if self.scene_chain.contains(&target.old()) || depth > 64 {
            self.warn(s, "cyclic scene strip");
            return self.blank();
        }
        let frame = target
            .int("r.sfra")
            .saturating_add(source as i64)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if s.int("flag") & (1 << 30) != 0
            && let Some(ed) = target.follow("ed")
        {
            let keys = scene_action(target, frame as f32);
            let outer = self.scene;
            let name = target.string("sequencer_colorspace_settings.name");
            if !name.is_empty() && Space::by_name(name).is_none() {
                self.warn(
                    s,
                    &format!(
                        "source scene '{}' has an unsupported sequencer color space '{name}'",
                        target.id_name()
                    ),
                );
            }
            let input = Space::scene(target);
            let output = std::mem::replace(&mut self.space, input);
            self.scene_chain.push(target.old());
            self.scene = target;
            let image = self.stack(ed, f64::from(frame), i64::MAX, &keys, depth + 1);
            self.scene = outer;
            self.space = output;
            self.scene_chain.pop();
            return input.convert(image, output);
        }
        let checkpoint = self.eng.checkpoint();
        let result = (|| {
            self.eng
                .vse_activate_scene(
                    target.old(),
                    s.string("scene_view_layer_name"),
                    s.ptr("scene_camera"),
                )
                .map_err(render_err)?;
            ensure_render_device(self.eng, None)?;
            native_render_one(
                self.eng,
                None,
                Some(frame),
                self.w as i32,
                self.h as i32,
                100,
                self.samples,
                self.device,
            )
        })();
        let restore = self.eng.restore(&checkpoint);
        if let Err(e) = restore {
            self.warn(s, &format!("failed to restore scene: {e}"));
            return self.blank();
        }
        match result {
            Ok(out) => {
                let use_linear = out.linear.len() == out.pixel_count();
                let pixels = if use_linear {
                    out.linear
                } else {
                    out.rgba
                        .chunks_exact(4)
                        .map(|p| {
                            let a = f32::from(p[3]) / 255.;
                            [
                                f32::from(p[0]) / 255. * a,
                                f32::from(p[1]) / 255. * a,
                                f32::from(p[2]) / 255. * a,
                                a,
                            ]
                        })
                        .collect()
                };
                let input = if use_linear {
                    Space::LINEAR
                } else {
                    Space::SRGB
                };
                input.convert(
                    Raster {
                        w: out.width as usize,
                        h: out.height as usize,
                        pixels: Arc::new(pixels),
                        float: use_linear,
                    },
                    self.space,
                )
            }
            Err(e) => {
                self.warn(s, &format!("scene render: {}", e.message));
                self.blank()
            }
        }
    }
}

fn media_path(blend: &Path, raw: &str) -> PathBuf {
    let raw = raw.replace('\\', "/");
    if let Some(local) = raw.strip_prefix("//") {
        return blend.parent().unwrap_or(Path::new(".")).join(local);
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        blend.parent().unwrap_or(Path::new(".")).join(path)
    }
}

#[allow(clippy::too_many_arguments)]
fn transformed(
    image: Raster,
    w: usize,
    h: usize,
    scale: [f32; 2],
    offset: [f32; 2],
    angle: f32,
    origin: [f32; 2],
    crop: [i32; 4],
    filter: i64,
    proxy: f32,
    flip: [bool; 2],
) -> Raster {
    if image.w == w
        && image.h == h
        && scale == [1.; 2]
        && offset == [0.; 2]
        && angle == 0.
        && crop == [0; 4]
        && flip == [false; 2]
        && proxy == 1.
    {
        return image;
    }
    let [sx, sy] = scale;
    let (sin, cos) = angle.sin_cos();
    let mut out = Raster::filled(w, h, [0.; 4]);
    out.float = image.float;
    if sx.abs() < f32::EPSILON || sy.abs() < f32::EPSILON || proxy <= 0.0 {
        return out;
    }
    let center = [image.w as f32 / 2., image.h as f32 / 2.];
    let canvas = [
        center[0] + ((w as i64 - image.w as i64) / 2) as f32,
        center[1] + ((h as i64 - image.h as i64) / 2) as f32,
    ];
    let pivot = [
        (origin[0] - 0.5) * image.w as f32 * proxy,
        (origin[1] - 0.5) * image.h as f32 * proxy,
    ];
    let nearest = filter == 0
        || filter < 0
            && scale == [1.; 2]
            && angle == 0.
            && offset.iter().all(|d| d.fract() == 0.)
            && proxy == 1.;
    let [left, right, bottom, top] = crop;
    let min = [left.max(0) as f32, bottom.max(0) as f32];
    let max = [
        (image.w as i32 - right.max(0)) as f32,
        (image.h as i32 - top.max(0)) as f32,
    ];
    for y in 0..h {
        for x in 0..w {
            // Blender flips the transformed and cropped output canvas, not the source.
            let tx = if flip[0] { w - 1 - x } else { x };
            let ty = if flip[1] { y } else { h - 1 - y };
            let dx = tx as f32 + 0.5 - canvas[0] - offset[0] - pivot[0];
            let dy = ty as f32 + 0.5 - canvas[1] - offset[1] - pivot[1];
            let u = ((cos * dx + sin * dy) / sx + pivot[0]) / proxy + center[0];
            let v = ((-sin * dx + cos * dy) / sy + pivot[1]) / proxy + center[1];
            if u < min[0] || u >= max[0] || v < min[1] || v >= max[1] {
                continue;
            }
            let iy = image.h as f32 - v;
            let p = if nearest {
                image.get(u.floor() as i32, iy.floor() as i32)
            } else {
                let u = u - 0.5;
                let v = iy - 0.5;
                let a = u.floor() as i32;
                let b = v.floor() as i32;
                if filter == 3 || filter == 4 {
                    let mut out = [0.; 4];
                    for j in -1..=2 {
                        for i in -1..=2 {
                            let e = color::cubic(u - (a + i) as f32, filter == 4)
                                * color::cubic(v - (b + j) as f32, filter == 4);
                            for (dst, src) in out.iter_mut().zip(image.get(a + i, b + j)) {
                                *dst += e * src;
                            }
                        }
                    }
                    out
                } else {
                    let u = u - a as f32;
                    let v = v - b as f32;
                    let [a, b, c, d] = [
                        image.get(a, b),
                        image.get(a + 1, b),
                        image.get(a, b + 1),
                        image.get(a + 1, b + 1),
                    ];
                    std::array::from_fn(|i| {
                        (a[i] * (1. - u) + b[i] * u) * (1. - v) + (c[i] * (1. - u) + d[i] * u) * v
                    })
                }
            };
            out.pixels_mut()[y * w + x] = p;
        }
    }
    out
}

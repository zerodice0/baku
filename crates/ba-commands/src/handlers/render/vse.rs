//! Blender 5.3 sequencer: colors in the working space, premultiplied alpha.
use super::*;
use ba_anim::action::{self, Values};
use ba_blend::Value as Record;
use ba_core::dom::vse::{bounds, fps, name, record_type, source_frame};
use rayon::prelude::*;
use std::collections::HashSet;
use std::sync::Arc;

mod color;
mod mask;
pub(super) mod playback;
pub(crate) mod sound;
mod space;
pub(crate) mod stereo;
use space::Space;
#[cfg(test)]
mod tests;
pub(crate) mod text;
pub(super) use sound::mix;

type Pixel = [f32; 4];
#[derive(Clone)]
struct Raster {
    w: usize,
    h: usize,
    pixels: std::sync::OnceLock<Arc<Vec<Pixel>>>,
    solid: Option<Pixel>,
    float: bool,
}
impl Raster {
    fn filled(w: usize, h: usize, p: Pixel) -> Self {
        Self { w, h, pixels: Default::default(), solid: Some(p), float: false }
    }
    fn from_pixels(w: usize, h: usize, pixels: Vec<Pixel>, float: bool) -> Self {
        Self { w, h, pixels: Arc::new(pixels).into(), solid: None, float }
    }
    fn materialize(&self) -> &Arc<Vec<Pixel>> {
        self.pixels.get_or_init(|| Arc::new(vec![self.solid.expect("uniform raster"); self.w * self.h]))
    }
    fn pixels(&self) -> &[Pixel] {
        self.materialize().as_slice()
    }
    fn into_pixels(self) -> Vec<Pixel> {
        if let Some(pixels) = self.pixels.into_inner() {
            Arc::unwrap_or_clone(pixels)
        } else {
            vec![self.solid.expect("uniform raster"); self.w * self.h]
        }
    }
    fn map(mut self, f: impl Fn(&mut Pixel) + Sync + Send) -> Self {
        if let Some(p) = &mut self.solid {
            f(p);
            self.pixels = Default::default();
            return self;
        }
        let pixels = self.pixels_mut();
        if pixels.len() >= 256 * 256 {
            pixels.par_iter_mut().with_min_len(8192).for_each(f);
        } else {
            pixels.iter_mut().for_each(f);
        }
        self
    }
    fn pixels_mut(&mut self) -> &mut Vec<Pixel> {
        self.materialize();
        self.solid = None;
        Arc::make_mut(self.pixels.get_mut().expect("materialized raster"))
    }
    fn pixel(&self, i: usize) -> Pixel {
        self.solid.unwrap_or_else(|| self.pixels()[i])
    }
    fn get(&self, x: i32, y: i32) -> Pixel {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            self.pixel(y as usize * self.w + x as usize)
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

struct SceneActions {
    data: ba_blend::rig::AnimData,
    actions: Vec<ba_blend::rig::Action>,
    stacks: ba_anim::fmodifier::Stacks,
}

fn scene_actions(scene: Record<'_>) -> Option<SceneActions> {
    let data = action::anim_data(scene)?;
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
    if actions.is_empty() { return None; }
    let stacks = ba_anim::fmodifier::stacks(scene.file(), &actions);
    Some(SceneActions { data, actions, stacks })
}

impl SceneActions {
    fn evaluate(&self, frame: f32) -> Values {
        action::evaluate_with(&self.data, &self.actions, frame, &Values::new(), &self.stacks).unwrap_or_default()
    }
}

fn scene_action(scene: Record<'_>, frame: f32) -> Values {
    scene_actions(scene).map_or_else(Values::new, |plan| plan.evaluate(frame))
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
    // The render pipeline requests VSE output at its integer frame. Preview and
    // the source time of a retimed Scene strip still use their own subframes.
    let time = f64::from(frame);
    let frames = scene_action(scene, time as f32);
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
        resolve: None,
        proxy_percent: None,
        preview_error: None,
        playback: None,
        preview_view: Some(scene.int("r.actview").max(0) as usize),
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
    let image = cx.stack(ed, time, i64::MAX, &frames, 0);
    let (display, white_balance) = scene_display_view(cx.eng).map_err(render_err)?;
    // Blender copies byte results that are already in display space, so no dither reaches them.
    let color = cx.eng.scene_color_settings();
    let untouched = !image.float
        && cx.space == Space::SRGB
        && !white_balance
        && !color.use_curve_mapping
        && color.display == "sRGB"
        && color.view == "Standard"
        && matches!(color.look.as_str(), "" | "None")
        && color.exposure == 0.
        && color.gamma == 1.;
    let rgba = if untouched {
        let pixels = image.pixels();
        pixels.par_iter().with_min_len(8192).map(|&p| {
            let (rgb, a) = color::straight(p);
            [rgb[0], rgb[1], rgb[2], a].map(color::byte)
        }).collect::<Vec<_>>().into_flattened()
    } else {
        Vec::new()
    };
    let linear = cx.space.convert(image, Space::LINEAR).into_pixels();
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
        preview_backend: None,
    };
    if !untouched {
        let dither = super::rna_f64(cx.eng, "scene.render.dither_intensity").unwrap_or(1.) as f32;
        display_linear(&mut out, &display, dither);
    }
    Ok(passes::Products::sequencer(out, export))
}

pub(crate) fn preview_sample(
    eng: &mut NativeEngine,
    source: ba_core::dom::Handle,
    parent: u64,
    position: [f64;2],
    size: i32,
    max_channel:i64,
    render_size: i64,
    resolve: &dyn Fn(&Path) -> anyhow::Result<PathBuf>,
) -> anyhow::Result<Option<[f32;4]>> {
    let doc=eng.checkpoint();
    let scene=doc.document().get(source.old()).ok_or_else(||anyhow::anyhow!("missing sequencer scene"))?;
    let owner=doc.document().get(parent).ok_or_else(||anyhow::anyhow!("missing displayed strips"))?;
    let proxy_percent = match render_size {
        25 | 50 | 75 => Some(render_size as u32),
        99 => Some(100),
        _ => None,
    };
    let scale = f64::from(proxy_percent.unwrap_or_else(|| scene.int("r.size").max(1) as u32)) / 100.0;
    let w=(scene.int("r.xsch").max(1) as f64*scale).max(1.) as usize;
    let h=(scene.int("r.ysch").max(1) as f64*scale).max(1.) as usize;
    anyhow::ensure!(w.checked_mul(h).is_some_and(|n|n<=64*1024*1024),"sequencer raster exceeds pixel limit");
    let fw=w as f64;let fh=h as f64;
    let xscale=f64::from(scene.float("r.xasp")/scene.float("r.yasp").max(f32::EPSILON)).max(f64::EPSILON);
    let [x,y]=[position[0]*scale/xscale+fw*0.5,fh*0.5-position[1]*scale];
    if !(0.0..fw).contains(&x)||!(0.0..fh).contains(&y){return Ok(None);}
    let frame=scene.int("r.cfra") as f64 + f64::from(scene.float("r.subframe"));
    let blend_path=PathBuf::from(eng.file_path());
    let mut cx=Context{eng,scene,w,h,samples:1,device:None,scene_chain:vec![source.old()],evaluating:HashSet::new(),blend_path,space:Space::scene(scene),warned:HashSet::new(),resolve:Some(resolve),proxy_percent,preview_error:None,playback:None,preview_view:None};
    let image=cx.stack(owner,frame,max_channel,&scene_action(scene,frame as f32),0);
    if let Some(error)=cx.preview_error.take(){anyhow::bail!("{error}");}
    let [x,y]=[x as i32,y as i32];
    let pad=size/2;
    let xs=(x-pad).max(0)..=(x+pad).min(w as i32-1);
    let ys=(y-pad).max(0)..=(y+pad).min(h as i32-1);
    let mut sum=[0.;4];
    let mut count=0;
    for y in ys {for x in xs.clone() {
        let pixel=image.get(x,y);
        for j in 0..4{sum[j]+=pixel[j];}
        count+=1;
    }}
    Ok(Some(sum.map(|x|x/count as f32)))
}

pub(crate) struct ProxyStorage {
    directory: Option<PathBuf>,
    pub(crate) custom_file: Option<PathBuf>,
}

impl ProxyStorage {
    pub(crate) fn new(blend: &Path, editor: Record<'_>, proxy: Record<'_>) -> Self {
        let global = editor.int("proxy_storage") == 1;
        let dir = proxy.string("dirpath");
        let directory = if global {
            let project = editor.string("proxy_dir");
            Some(media_path(blend, if project.is_empty() { "//BL_proxy" } else { project }))
        } else if proxy.int("storage") & 4 != 0 {
            Some(media_path(blend, dir))
        } else {
            None
        };
        let custom_file = (!global && proxy.int("storage") & 2 != 0).then(|| {
            media_path(blend, dir).join(proxy.string("filename"))
        });
        Self { directory, custom_file }
    }

    fn custom(&self, view: usize) -> Option<PathBuf> {
        let mut path = self.custom_file.clone()?;
        if view > 0 {
            let mut name = path.file_name()?.to_owned();
            name.push(format!("__{view}"));
            path.set_file_name(name);
        }
        Some(path)
    }

    pub(crate) fn generated(&self, source: &Path, kind: i64, percent: u32, stream: i64, view: usize) -> Option<PathBuf> {
        let filename = source.file_name()?.to_str()?;
        let default = || source.parent().unwrap_or(Path::new("")).join("BL_proxy");
        if kind == 0 {
            let root = self.directory.clone().unwrap_or_else(default);
            let suffix = if view == 0 { String::new() } else { format!("_{view}") };
            Some(root.join("images").join(percent.to_string()).join(format!("{filename}_proxy{suffix}.jpg")))
        } else if kind == 3 {
            let root = self.directory.clone().unwrap_or_else(default).join(filename);
            let suffix = if stream > 0 { format!("_st{stream}") } else { String::new() };
            Some(root.join(format!("proxy_{percent}{suffix}.avi")))
        } else {
            None
        }
    }
}

pub(crate) fn individual_media_sources(scene: Record<'_>, strip: Record<'_>, source: &Path) -> Option<Vec<PathBuf>> {
    if scene.int("r.scemode") & (1 << 21) == 0 || strip.int("views_format") != 0
        || strip.int("flag") & (1 << 29) == 0
    {
        return None;
    }
    let stereo = scene.int("r.views_format") == 0;
    let views = || scene.list("r.views").filter(|view| view.int("viewflag") & 1 == 0
        && (!stereo || matches!(view.string("name"), "left" | "right")));
    let stem = source.file_stem()?.to_str()?;
    let ext = source.extension()?.to_str()?;
    let prefix = views().find_map(|v| stem.strip_suffix(v.string("suffix")))?;
    if prefix.is_empty() { return None; }
    Some(views().map(|view| source.with_file_name(format!("{prefix}{}.{ext}", view.string("suffix")))).collect())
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
    resolve: Option<&'a dyn Fn(&Path) -> anyhow::Result<PathBuf>>,
    proxy_percent: Option<u32>,
    preview_error: Option<String>,
    playback: Option<&'a mut playback::Frames>,
    preview_view: Option<usize>,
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
                self.preprocess(s, previous.clone(), parent, t, keys, &path, depth, 1.)
            } else {
                self.strip(parent, s, t, keys, depth + 1)
            };
            out = Some(match out {
                _ if mode == 0 => draw,
                // A blending strip at the bottom of the stack blends over transparent black.
                None => color::blend(Raster::filled(draw.w, draw.h, [0.; 4]), draw, mode, factor),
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
        let independent = keys.is_empty() && s.ptr("modifiers.first") == 0 && matches!(ty, 0 | 28 | 41);
        let time = if independent {
            if ty == 0 { source.round().to_bits() } else { 0 }
        } else { t.to_bits() };
        let cache_key = (self.scene.old(), parent.old(), s.old(), time);
        if let Some(image) = self.playback.as_ref().and_then(|frames| frames.strip(&cache_key)) {
            self.evaluating.remove(&(self.scene.old(), s.old()));
            return image;
        }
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
        let mut media_scale = 1.0;
        let mut result = match ty {
            0 | 3 | 6 => match self.media(s, source) {
                Ok((p, scale)) => { media_scale = scale; p }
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
                    let image = mask::render(id, self.w, self.h, source as f32, float);
                    let input = if float { Space::LINEAR } else { Space::SRGB };
                    input.convert(image, self.space)
                } else {
                    self.warn(s, "mask ID is missing");
                    self.blank()
                }
            }
            16 => {
                if let Some(tree) = data.and_then(|d| d.follow("node_group")) {
                    let a = inputs[0].map(|x| self.strip(parent, x, t, keys, depth + 1));
                    let b = inputs[1].map(|x| self.strip(parent, x, t, keys, depth + 1));
                    self.composite(
                        s,
                        tree,
                        [a.as_ref(), b.as_ref()],
                        Some(factor),
                        [self.w, self.h],
                    )
                    .unwrap_or_else(|| self.blank())
                } else {
                    let mut black = Raster::filled(self.w, self.h, [0., 0., 0., 1.]);
                    black.float = true;
                    black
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
                    42 => color::color_mix(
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
                    match text::render(d, self.w, self.h, self.scale(), &self.blend_path, self.resolve) {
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
        result = self.preprocess(s, result, parent, t, keys, &path, depth, media_scale);
        self.evaluating.remove(&(self.scene.old(), s.old()));
        if !super::super::jobs::is_cancelled() && let Some(frames) = self.playback.as_mut() {
            frames.store_strip(cache_key, result.clone());
        }
        result
    }
    fn scale(&self) -> f32 {
        let w = self.scene.int("r.xsch").max(1) as f32;
        self.w as f32 / w
    }
    fn media(&mut self, s: Record<'_>, source: f64) -> anyhow::Result<(Raster, f32)> {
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
        let stereo = self.preview_view.and_then(|_| stereo::PackedStereo::from_strip(self.scene, s));
        let views = self.preview_view.and_then(|_| individual_media_sources(self.scene, s, &path));
        let view = self.preview_view.filter(|&view| {
            stereo.is_some() && view < 2 || views.as_ref().is_some_and(|v| view < v.len())
        }).unwrap_or(0);
        let view_path = views.as_ref().and_then(|v| v.get(view)).unwrap_or(&path);
        let preview_resolve=self.resolve;
        let resolve = |p: PathBuf| {
            let p = if let Some(resolve) = preview_resolve { resolve(&p)? } else { p };
            super::file_scope::approved_input(p).map_err(anyhow::Error::msg)
        };
        let mut proxy_scale = 1.0;
        let mut proxy_in_scene_space = false;
        let mut already_unpacked = false;
        let mut raster = None;
        if s.int("flag") & (1 << 15) != 0
            && let Some(percent) = self.proxy_percent
            && let Some(editor) = self.scene.follow("ed")
            && let Some(proxy) = s.follow("data").and_then(|d| d.follow("proxy"))
        {
            let flag = match percent { 25 => 1, 50 => 2, 75 => 4, _ => 8 };
            if proxy.int("build_size_flags") & flag != 0 {
                let storage = ProxyStorage::new(&self.blend_path, editor, proxy);
                let custom = storage.custom_file.is_some();
                let proxy_source = if ty == 0 { &path } else { view_path };
                if let Some(candidate) = storage.custom(view).or_else(|| storage.generated(proxy_source, ty, percent, s.int("streamindex"), view))
                    && let Ok(candidate)=resolve(candidate) && candidate.is_file()
                {
                    let video=custom||ty!=0;
                    match self.decode_media_raster(&candidate,video,idx,0,s.int("alpha_mode")==1) {
                        Ok(proxy)=>{
                            proxy_scale=percent as f32*0.01;
                            proxy_in_scene_space=!video;
                            already_unpacked = ty == 0;
                            raster=Some(proxy);
                        }
                        Err(error)=>self.warn(s,&format!("proxy decode failed, using source: {error:#}")),
                    }
                }
            }
        }
        if s.int("flag") & (1 << 4) != 0 && ty != 0 {
            self.warn(s, "movie deinterlacing is not supported");
        }
        let raster=if let Some(raster)=raster{raster}else{
            let original = if view_path != &path {
                resolve(view_path.clone()).ok().filter(|path| path.is_file())
            } else { None };
            let path = match original { Some(path) => path, None => resolve(path)? };
            ensure!(path.is_file(), "file '{}' is missing", path.display());
            self.decode_media_raster(&path,ty!=0,idx,s.int("streamindex").max(0) as u32,s.int("alpha_mode")==1)?
        };
        let raster = if !already_unpacked && let Some(stereo) = stereo {
            stereo.raster(&raster, view).ok_or_else(|| anyhow::anyhow!("invalid packed stereo media dimensions"))?
        } else { raster };
        if proxy_in_scene_space { return Ok((raster, proxy_scale)); }
        let from = match space {
            "Non-Color" | "Raw" => return Ok((raster, proxy_scale)),
            "" if raster.float => Space::LINEAR,
            "" => Space::SRGB,
            name => match Space::by_name(name) {
                Some(space) => space,
                None => {
                    let target = self.scene.string("sequencer_colorspace_settings.name");
                    let target = if target.is_empty() { "sRGB" } else { target };
                    if let Some(transform) = ba_imaging::view::ColorTransform::new(name, target) {
                        let mut raster = raster.map(|p| {
                            let (c, a) = color::straight(*p);
                            let [r, g, b] = transform.apply(c);
                            let scale = if a > 0. { a } else { 1. };
                            *p = [r * scale, g * scale, b * scale, a];
                        });
                        raster.float = true;
                        return Ok((raster, proxy_scale));
                    }
                    self.warn(s, &format!("input color space '{name}' is not supported"));
                    if raster.float { Space::LINEAR } else { Space::SRGB }
                }
            },
        };
        Ok((from.convert(raster, self.space), proxy_scale))
    }

    fn decode_media_raster(&mut self,path:&Path,video:bool,idx:usize,stream:u32,premul:bool)->anyhow::Result<Raster>{
        use anyhow::ensure;
        let frame = if video { u32::try_from(idx)? } else { 0 };
        if let Some(image) = self.playback.as_ref().and_then(|cache| cache.media(path, video, frame, stream, premul)) {
            return Ok(image);
        }
        let raster = if video {
            let image = match &mut self.playback {
                Some(cache) => cache.picture(path, stream, frame)?,
                None => Arc::new(ba_edit::codec::movie_frame_stream(path,stream,frame)?),
            };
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
            Raster::from_pixels(w as usize, h as usize, pixels, false)
        } else {
            let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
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
            let mut pixels = Vec::with_capacity(w * h);
            for p in img.chunks_exact(4) {
                pixels.push(if premul {
                    [p[0], p[1], p[2], p[3]]
                } else {
                    [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]]
                });
            }
            Raster::from_pixels(w, h, pixels, float)
        };
        if let Some(cache) = &mut self.playback {
            cache.store_media(path, video, frame, stream, premul, raster.clone());
        }
        Ok(raster)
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
            linear[0].as_ref().map(Raster::pixels),
            linear[1].as_ref().map(Raster::pixels),
        ];
        match super::compositor::strip_group(
            self.eng, self.scene, tree, s, w as u32, h as u32, planes, factor, self.resolve,
        ) {
            Ok(out) => Some(Space::LINEAR.convert(
                Raster::from_pixels(w, h, out.pixels, true),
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
        media_scale: f32,
    ) -> Raster {
        let flags = s.int("flag");
        let sat = scalar(keys, &format!("{path}.color_saturation"), s, "sat");
        let mut gain = scalar(keys, &format!("{path}.color_multiply"), s, "mul");
        if s.int("blend_mode") == 0 {
            gain *= sampled(
                keys,
                &format!("{path}.blend_alpha"),
                0,
                s.float("blend_opacity") / 100.0,
            );
        }
        raster = color::strip_color(raster, sat, gain, flags & (1 << 21) != 0, flags & (1 << 13) != 0);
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
            self.scale() / media_scale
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
                        mask::render(id, self.w, self.h, t as f32 - offset, false)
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
            ["left", "right", "bottom", "top"].map(|field| (c.int(field) as f32 * media_scale).round() as i32)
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
        if depth > 64 || target.old() == self.scene.old()
            || s.int("flag") & (1 << 30) != 0 && self.scene_chain.contains(&target.old())
        {
            self.warn(s, "cyclic scene strip");
            return self.blank();
        }
        let time = (target.int("r.sfra") as f64 + source).clamp(-1_048_574., 1_048_574.);
        if s.int("flag") & (1 << 30) != 0
            && let Some(ed) = target.follow("ed")
        {
            let keys = scene_action(target, time as f32);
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
            let image = self.stack(ed, time, i64::MAX, &keys, depth + 1);
            self.scene = outer;
            self.space = output;
            self.scene_chain.pop();
            return input.convert(image, output);
        }
        if self.resolve.is_some() && !super::file_scope::confined_inputs() {
            self.preview_error = Some("camera scene sampling requires a confined camera renderer".into());
            return self.blank();
        }
        let frame = time.floor() as i32;
        let subframe = (time - f64::from(frame)) as f32;
        let render = |engine: &mut NativeEngine| {
            engine.defer_edit_no_flush(|eng| {
                eng.vse_activate_scene(target.old(), s.string("scene_view_layer_name"), s.ptr("scene_camera"))?;
                eng.frame_set_subframe_for_render(frame, subframe)
            }).map_err(render_err)?;
            ensure_render_device(engine, None)?;
            // A scene strip is a linear input to its parent. Do not apply the
            // child scene's display view before the parent's view transform.
            native_render_products(
                engine, None, None, self.w as i32, self.h as i32, 100, self.samples, -1,
                self.device, true, true, None, None,
            ).map(|products| products.image)
        };
        let result = if self.playback.is_some() || self.resolve.is_some() {
            super::file_scope::with_sample_only(|| render(&mut self.eng.preview_candidate()))
        } else {
            let checkpoint = self.eng.checkpoint();
            let result = render(self.eng);
            if let Err(e) = self.eng.restore(&checkpoint) {
                self.warn(s, &format!("failed to restore scene: {e}"));
                return self.blank();
            }
            result
        };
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
                    Raster::from_pixels(out.width as usize, out.height as usize, pixels, use_linear),
                    self.space,
                )
            }
            Err(e) => {
                if self.resolve.is_some() {
                    self.preview_error = Some(e.message);
                } else {
                    self.warn(s, &format!("scene render: {}", e.message));
                }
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
    let transform_row = |(y, row): (usize, &mut [Pixel])| {
        // Blender flips the transformed and cropped output canvas, not the source.
        let ty = if flip[1] { y } else { h - 1 - y };
        let dy = ty as f32 + 0.5 - canvas[1] - offset[1] - pivot[1];
        let sample = |x: usize| {
            let tx = if flip[0] { w - 1 - x } else { x };
            let dx = tx as f32 + 0.5 - canvas[0] - offset[0] - pivot[0];
            let u = ((cos * dx + sin * dy) / sx + pivot[0]) / proxy + center[0];
            let v = ((-sin * dx + cos * dy) / sy + pivot[1]) / proxy + center[1];
            (!(u < min[0] || u >= max[0] || v < min[1] || v >= max[1])).then_some((u, v))
        };
        if let Some(p) = image.solid {
            let middle = w / 2;
            if sample(middle).is_some() {
                // The intersection of a row with the transformed crop is one
                // span. Find its edges using the same sample-center predicate.
                let edge = |mut first, mut end, inside| {
                    while first < end {
                        let x = first + (end - first) / 2;
                        if sample(x).is_some() == inside { end = x; }
                        else { first = x + 1; }
                    }
                    first
                };
                let left = if sample(0).is_some() { 0 } else { edge(0, middle, true) };
                let right = if sample(w - 1).is_some() { w } else { edge(middle, w, false) };
                row[left..right].fill(p);
            } else {
                for (x, pixel) in row.iter_mut().enumerate() {
                    if sample(x).is_some() { *pixel = p; }
                }
            }
            return;
        }
        for (x, pixel) in row.iter_mut().enumerate() {
            let Some((u, v)) = sample(x) else { continue };
            let iy = image.h as f32 - v;
            let p = if nearest {
                image.get(u.floor() as i32, image.h as i32 - 1 - v.floor() as i32)
            } else {
                // Crop tests the sample center; the interpolation footprint is
                // extended at the original raster boundary, not faded out.
                let get = |x: i32, y: i32| {
                    let p = image.get(x.clamp(0, image.w as i32 - 1), y.clamp(0, image.h as i32 - 1));
                    if image.float { p } else { color::bytes(p).map(f32::from) }
                };
                let u = u - 0.5;
                let v = iy - 0.5;
                let a = u.floor() as i32;
                let b = v.floor() as i32;
                let p = if filter == 3 || filter == 4 {
                    let mut out = [0.; 4];
                    for j in -1..=2 {
                        for i in -1..=2 {
                            let e = color::cubic(u - (a + i) as f32, filter == 4)
                                * color::cubic(v - (b + j) as f32, filter == 4);
                            for (dst, src) in out.iter_mut().zip(get(a + i, b + j)) {
                                *dst += e * src;
                            }
                        }
                    }
                    out
                } else {
                    let u = u - a as f32;
                    let v = v - b as f32;
                    let [a, b, c, d] = [
                        get(a, b),
                        get(a + 1, b),
                        get(a, b + 1),
                        get(a + 1, b + 1),
                    ];
                    std::array::from_fn(|i| {
                        (a[i] * (1. - u) + b[i] * u) * (1. - v) + (c[i] * (1. - u) + d[i] * u) * v
                    })
                };
                if image.float { p } else { color::from_bytes(p.map(|v| v.round() as u8)) }
            };
            *pixel = p;
        }
    };
    let pixels = out.pixels_mut();
    if pixels.len() >= 256 * 256 {
        pixels.par_chunks_mut(w).with_min_len(8).enumerate().for_each(transform_row);
    } else {
        pixels.chunks_mut(w).enumerate().for_each(transform_row);
    }
    if !nearest {
        let forward = |[x, y]: [f32; 2]| {
            let u = ((x - center[0]) * proxy - pivot[0]) * sx;
            let v = ((y - center[1]) * proxy - pivot[1]) * sy;
            [
                cos * u - sin * v + canvas[0] + offset[0] + pivot[0],
                sin * u + cos * v + canvas[1] + offset[1] + pivot[1],
            ]
        };
        let corners = [min, [max[0], min[1]], max, [min[0], max[1]]].map(forward);
        let float = out.float;
        let pixels = out.pixels_mut();
        for i in 0..4 {
            let [a, b] = [corners[i], corners[(i+1)%4]];
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let steep = dy.abs() >= dx.abs();
            let (length, minor, start) = if steep { (dy.abs(), dx.abs(), a[0]) } else { (dx.abs(), dy.abs(), a[1]) };
            if length < 1. || (minor < 1e-6 && (start - start.round()).abs() < 0.01) {
                continue;
            }
            let [dx, dy] = [dx / length, dy / length];
            // Clip the DDA's major axis before traversing an off-screen edge.
            let (start, step, extent) = if steep { (a[1], dy, h) } else { (a[0], dx, w) };
            let ends = [(-1. - start) / step, (extent as f32 - start) / step];
            let first = ends[0].min(ends[1]).floor().max(0.) as usize;
            let last = ends[0].max(ends[1]).ceil().min(length.ceil()).max(0.) as usize;
            for j in first..last {
                let x = a[0] + j as f32 * dx;
                let y = a[1] + j as f32 * dy;
                let [ix, iy] = [x as i32, y as i32];
                if ix < 0 || iy < 0 || ix as usize >= w || iy as usize >= h { continue; }
                let d = if steep { (ix as f32 - x).abs() } else { (iy as f32 - y).abs() };
                let coverage = if (steep && dy < 0.) || (!steep && dx > 0.) { 1. - d } else { d };
                let coverage = coverage.clamp(0., 1.).powi(2);
                let ix = if flip[0] { w - 1 - ix as usize } else { ix as usize };
                let iy = if flip[1] { iy as usize } else { h - 1 - iy as usize };
                let p = &mut pixels[iy * w + ix];
                if float {
                    p.iter_mut().for_each(|v| *v *= coverage);
                } else {
                    let (rgb, alpha) = color::straight(*p);
                    let alpha = f32::from((f32::from(color::byte(alpha)) * coverage) as u8) / 255.;
                    *p = [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha];
                }
            }
        }
    }
    out
}

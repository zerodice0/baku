use super::*;
use ba_core::blend_bridge::motion_tracking;
use ba_core::dom::{TrackingFrame, media::ImagePixels};
use ba_imaging::view::ColorTransform;
use ba_track::Intrinsics;
use glam::DVec2;
use std::{path::{Path, PathBuf}, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Key { clip: u64, frame: i32, size: i64, flags: i64 }

impl Key {
    fn new(clip: Record<'_>, frame: i32, user: Option<Record<'_>>) -> Self {
        Self {
            clip: clip.old(), frame,
            size: user.map_or(0, |v| v.int("render_size")),
            flags: user.map_or(0, |v| v.int("render_flag")),
        }
    }
}

fn rgb_data(img: &image::RgbImage, convert: ColorTransform) -> Result<Data<'static>, CommandError> {
    let size = Shape::new(img.width(), img.height())?;
    let pixels = img.as_raw().as_chunks::<3>().0.iter().map(|p| {
        let [r, g, b] = convert.apply(p.map(|x| f32::from(x) / 255.));
        [r, g, b, 1.]
    }).collect();
    Ok(Data::owned(size, pixels))
}

fn image_data(image: &ImagePixels, convert: ColorTransform) -> Result<Data<'static>, CommandError> {
    let size = Shape::new(image.width, image.height)?;
    let pixels = image.rgba.chunks_exact(size.w * 4).rev().flat_map(|r| r.as_chunks::<4>().0).map(|p| {
        let a = p[3];
        let [r, g, b] = convert.apply([p[0], p[1], p[2]]);
        [r * a, g * a, b * a, a]
    }).collect();
    Ok(Data::owned(size, pixels))
}

pub(super) fn transform(name: &str) -> Result<ColorTransform, CommandError> {
    let name = if name.is_empty() { "sRGB" } else { name };
    ColorTransform::new(name, "Linear Rec.709").ok_or_else(|| invalid(format!("unsupported Movie Clip color space {name:?}")))
}

impl<'a> Compiler<'a> {
    fn movie_path(&self, path: PathBuf) -> Result<PathBuf, CommandError> {
        if let Some(resolve) = self.image_resolve {
            return resolve(&path).map_err(|err| invalid(err.to_string()));
        }
        if super::super::file_scope::jailed() {
            return super::super::file_scope::approved_input(path).map_err(invalid);
        }
        crate::handlers::assets::confined_source(&path).unwrap_or(Ok(path))
    }

    fn decode_frame(&self, path: PathBuf, movie: bool, index: i32) -> Result<Option<Arc<TrackingFrame>>, CommandError> {
        let path = self.movie_path(path)?;
        if !path.is_file() { return Ok(None); }
        if let Some(frame) = self.eng.tracking_cached_frame(&path, index) { return Ok(Some(frame)); }
        let frame = if movie {
            let img = ba_edit::codec::movie_frame_stream(&path, 0, index as u32)
                .map_err(|e| invalid(format!("Movie Clip: {e}")))?;
            TrackingFrame::Movie(img)
        } else {
            let bytes = std::fs::read(&path).map_err(|e| invalid(format!("Movie Clip: {e}")))?;
            let img = ba_core::dom::media::decode_bounded_image_pixels(&bytes).map_err(super::super::render_err)?;
            TrackingFrame::Image(Arc::new(img))
        };
        Ok(Some(Arc::new(frame)))
    }

    fn movie_input_step(&mut self, clip: Record<'a>, key: Key) -> Result<Option<usize>, CommandError> {
        if let Some(&step) = self.movie_steps.get(&key) { return Ok(step); }
        let step = self.load_movie_input(clip, key)?.map(|v| self.push(Step::Image(v)));
        self.movie_steps.insert(key, step);
        Ok(step)
    }

    fn original_movie_frame(&self, path: PathBuf, movie: bool, index: i32) -> Result<Option<Arc<TrackingFrame>>, CommandError> {
        let path = if movie { path } else {
            let Some(path) = motion_tracking::sequence_frame_path(&path, index) else { return Ok(None); };
            path
        };
        self.decode_frame(path, movie, index)
    }

    fn movie_source(&self, clip: Record<'a>, frame: i32) -> Result<Option<(PathBuf, i32)>, CommandError> {
        let index = frame.saturating_sub(1).saturating_add(clip.int("frame_offset") as i32);
        if index < 0 { return Ok(None); }
        let h = self.eng.find(Kind::MovieClip, clip.id_name()).map_err(super::super::render_err)?;
        let raw = self.eng.apidata_movieclip_filepath(h).map_err(super::super::render_err)?;
        if raw.is_empty() { return Ok(None); }
        Ok(Some((PathBuf::from(crate::expand_path(raw, &self.eng.file_path())?), index)))
    }

    pub(super) fn read_keying_frame(&mut self, clip: Record<'a>, frame: i32) -> Result<Option<Arc<TrackingFrame>>, CommandError> {
        let key = Key::new(clip, frame, None);
        if let Some(image) = self.keying_frames.get(&key) { return Ok(image.clone()); }
        let image = match self.movie_source(clip, frame)? {
            Some((path, index)) => self.original_movie_frame(path, clip.int("source") == 2, index)?,
            None => None,
        };
        self.keying_frames.insert(key, image.clone());
        Ok(image)
    }

    fn load_movie_input(&self, clip: Record<'a>, key: Key) -> Result<Option<Data<'static>>, CommandError> {
        let Some((path, index)) = self.movie_source(clip, key.frame)? else { return Ok(None); };
        let movie = clip.int("source") == 2;
        let color_space = clip.string("colorspace_settings.name");
        let convert = transform(color_space)?;
        let undistorted = key.flags & 1 != 0;
        if clip.int("flag") & 1 != 0 && matches!(key.size, 1..=4) {
            let custom = clip.int("flag") & 2 != 0;
            let base = if custom {
                PathBuf::from(crate::expand_path(clip.string("proxy.dir"), &self.eng.file_path())?)
            } else {
                path.parent().unwrap_or(Path::new("")).join("BL_proxy")
            };
            let Some(filename) = path.file_name() else { return Ok(None); };
            let percent = 25 * key.size;
            let (proxy, avi) = if !movie || undistorted {
                let suffix = if undistorted { "_undistorted" } else { "" };
                (base.join(filename).join(format!("proxy_{percent}{suffix}")).join(format!("{:08}.jpg", i64::from(index) + 1)), false)
            } else {
                let target = if custom { base } else { base.join(filename) };
                (target.join(format!("proxy_{percent}.avi")), true)
            };
            if let Some(frame) = self.decode_frame(proxy, avi, index)? {
                return frame_data(&frame, if movie { convert } else { transform("sRGB")? }).map(Some);
            }
            if key.flags & 2 == 0 { return Ok(None); }
        }
        let frame = match self.keying_frames.get(&Key::new(clip, key.frame, None)) {
            Some(frame) => frame.clone(),
            None => self.original_movie_frame(path, movie, index)?,
        };
        let Some(frame) = frame else { return Ok(None); };
        let input = frame_data(&frame, convert)?;
        if undistorted && let Some(camera) = motion_tracking::lens(clip) {
            return remap_image(&input, camera, motion_tracking::clip_extent(clip), false, false).map(Some).map_err(invalid);
        }
        Ok(Some(input))
    }

    pub(super) fn movie_clip(&mut self, node: Record<'a>, output: &str) -> Result<usize, CommandError> {
        let scalar = |v| Step::Constant(pixels::scalar(v));
        let fallback = || if matches!(output, "Alpha" | "Scale") { scalar(1.) } else { Step::Constant([0.; 4]) };
        let Some(clip) = node.follow("id").filter(|v| v.ty() == "MovieClip") else { return Ok(self.push(fallback())); };
        let frame = (self.scene.int("r.cfra") as i32).saturating_sub(clip.int("start_frame") as i32).saturating_add(1);
        let key = Key::new(clip, frame, node.follow("storage"));
        let Some(input) = self.movie_input_step(clip, key)? else { return Ok(self.push(fallback())); };
        match output {
            "Image" => Ok(input),
            "Alpha" => Ok(self.extract_alpha(node, input)),
            _ => {
                let Some(i) = ["Offset X", "Offset Y", "Scale", "Angle"].iter().position(|&s| s == output) else {
                    return Err(node_error(node, "unknown Movie Clip output"));
                };
                let Some(size) = (match &self.steps[input] { Step::Image(v) => v.shape(), _ => None }) else { return Ok(self.push(fallback())); };
                let values = self.stabilization.entry(key).or_insert_with(|| motion_tracking::stabilization(clip, frame, [size.w as f32, size.h as f32]));
                let v = values[i];
                Ok(self.push(scalar(v)))
            }
        }
    }
}

fn frame_data(frame: &TrackingFrame, convert: ColorTransform) -> Result<Data<'static>, CommandError> {
    match frame {
        TrackingFrame::Movie(p) => rgb_data(p, convert),
        TrackingFrame::Image(p) => image_data(p, convert),
    }
}

pub(super) fn remap<'a>(values: &[Data<'a>], camera: Intrinsics, calibration: [f64; 2]) -> Result<Data<'a>, String> {
    remap_image(&values[0], camera, calibration, values[1].scalar("Type")? != 0., true)
}

fn remap_image<'a>(data: &Data<'a>, camera: Intrinsics, calibration: [f64; 2], distort: bool, expand: bool) -> Result<Data<'a>, String> {
    if camera.focal <= 0. || camera.image_size.contains(&0) || camera.radial == [0.; 4] && camera.tangential == [0.; 2] {
        return Ok(data.clone());
    }
    let plane = data.realized();
    let Some((original, source)) = plane.plane() else { return Ok(data.clone()); };
    let dim = DVec2::new(original.w as f64, original.h as f64);
    let cal = DVec2::from_array(calibration);
    let cal = if cal.min_element() > 0. { cal } else { dim };
    let center = DVec2::from_array(camera.principal);
    let focal = DVec2::new(camera.focal, camera.focal * camera.aspect);
    let map = |coord: DVec2, distort| {
        let coord = coord * cal / dim;
        let coord = if distort { camera.project((coord - center) / focal) } else { camera.unproject(coord) * focal + center };
        coord * dim / cal
    };
    let mut min = DVec2::ZERO;
    let mut max = dim;
    if expand {
        min = DVec2::splat(f64::INFINITY);
        max = DVec2::splat(f64::NEG_INFINITY);
        for i in 0..=original.h {
            let y = i as f64;
            min.x = min.x.min(map(DVec2::new(0., y), distort).x);
            max.x = max.x.max(map(DVec2::new(dim.x, y), distort).x);
        }
        for i in 0..=original.w {
            let x = i as f64;
            min.y = min.y.min(map(DVec2::new(x, 0.), distort).y);
            max.y = max.y.max(map(DVec2::new(x, dim.y), distort).y);
        }
        min = min.floor().clamp(-dim, dim);
        max = max.ceil().clamp(DVec2::ZERO, 2. * dim);
        if !min.is_finite() || !max.is_finite() || (max - min).min_element() < 1. {
            return Err("movie distortion has an empty output domain".into());
        }
    }
    let size = Shape::new((max.x - min.x) as u32, (max.y - min.y) as u32).map_err(|e| e.message)?;
    let result = pixels::frame_pixels(size, |x, y| {
        let dst = DVec2::new(x as f64 + 0.5, size.h as f64 - y as f64 - 0.5) + min;
        let p = map(dst, !distort);
        if !p.is_finite() { return [0.; 4]; }
        pixels::sample(source, original, p.x as f32 - 0.5, (dim.y - p.y) as f32 - 0.5, 1, [0; 2])
    });
    let result = Data::owned(size, result);
    let offset = (min + ((max - min) - dim) * 0.5).as_vec2();
    if offset == glam::Vec2::ZERO { return Ok(result); }
    Ok(result.transformed(size, pixels::Sampling {
        forward: [[1., 0., offset.x], [0., 1., offset.y]],
        inverse: [[1., 0., -offset.x], [0., 1., -offset.y]],
        interpolation: 1,
        extension: [0; 2],
        gpu_filter: None,
    }))
}

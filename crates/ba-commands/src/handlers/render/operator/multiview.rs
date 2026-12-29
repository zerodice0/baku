use super::*;
use glam::{Mat4, Vec3};

pub(super) struct Eye {
    index: Option<i32>,
    pub name: String,
    pub suffix: String,
    stereo: bool,
}

pub(super) struct Views {
    pub eyes: Vec<Eye>,
    pub packing: Packing,
    camera_suffixes: Vec<String>,
}

#[derive(Clone, Copy)]
pub(super) enum Packing {
    Individual,
    Exr,
    Stereo { mode: i64, flags: i64, anaglyph: i64, interlace: i64 },
}

impl Views {
    pub fn read(scene: ba_blend::Value<'_>, format: &str) -> Result<Self, CommandError> {
        if scene.int("r.scemode") & (1 << 21) == 0 {
            return Ok(Self { eyes: vec![Eye { index: None, name: String::new(), suffix: String::new(), stereo: false }],
                packing: Packing::Individual, camera_suffixes: Vec::new() });
        }
        let stereo = scene.int("r.views_format") == 0;
        let eyes: Vec<_> = scene.list("r.views").enumerate().filter_map(|(index, view)| {
            let name = view.string("name");
            (view.int("viewflag") & 1 == 0 && (!stereo || matches!(name, "left" | "right")))
                .then(|| Eye { index: Some(index as i32), name: name.to_owned(), suffix: view.string("suffix").to_owned(), stereo })
        }).collect();
        if eyes.is_empty() { return Err(invalid("No enabled render views", "Enable at least one view.")); }
        let packing = match scene.int("r.im_format.views_format") {
            2 if matches!(format, "OPEN_EXR" | "OPEN_EXR_MULTILAYER") => Packing::Exr,
            1 if stereo && eyes.len() == 2 => {
                let settings = scene.field("r.im_format.stereo3d_format")
                    .ok_or_else(|| invalid("Missing stereo settings", "Select an output display mode."))?;
                Packing::Stereo { mode: settings.int("display_mode"), flags: settings.int("flag"),
                    anaglyph: settings.int("anaglyph_type"), interlace: settings.int("interlace_type") }
            }
            _ => Packing::Individual,
        };
        let mut camera_suffixes: Vec<_> = scene.list("r.views").map(|view| view.string("suffix").to_owned()).collect();
        camera_suffixes.sort_by_key(|suffix| std::cmp::Reverse(suffix.len()));
        Ok(Self { eyes, packing, camera_suffixes })
    }

    pub fn paths(&self, name: &str) -> Vec<String> {
        if matches!(self.packing, Packing::Individual) {
            self.eyes.iter().map(|eye| suffix(name, &eye.suffix)).collect()
        } else { vec![name.to_owned()] }
    }

    pub fn draw(&self, engine: &mut NativeEngine, eye: &Eye, camera: Option<Handle>,
        uses_camera: bool, cycles: bool, draw: impl FnOnce(&mut NativeEngine) -> Result<passes::Products, CommandError>,
    ) -> Result<passes::Products, CommandError> {
        let Some(index) = eye.index else { return draw(engine); };
        let checkpoint = engine.checkpoint();
        let result = (|| {
            let scene = engine.active_scene().map_err(render_err)?;
            engine.set_i32(scene, "render.views.active_index", index).map_err(render_err)?;
            let camera = if !uses_camera { None } else {
                let camera = camera.or_else(|| {
                    let frame = engine.frame();
                    crate::shots::scene_shots(engine, frame, frame).0.first()
                        .and_then(|shot| engine.find(ba_core::dom::Kind::Object, &shot.camera).ok())
                }).or(engine.ptr(scene, "camera").map_err(render_err)?);
                camera.map(|camera| self.eye_camera(engine,scene,camera,eye,cycles)).transpose()?
            };
            let _override = camera.map(|camera| {
                let name = engine.value(camera).map_err(render_err)?.id_name().to_owned();
                CameraOverride::through(engine, &name)
            }).transpose()?;
            draw(engine)
        })();
        let restored = engine.restore(&checkpoint).map_err(render_err);
        let products = result?;
        restored?;
        Ok(products)
    }

    fn eye_camera(&self, engine: &mut NativeEngine, scene: Handle, camera: Handle, eye: &Eye, cycles: bool) -> Result<Handle, CommandError> {
        let record = engine.value(camera).map_err(render_err)?;
        if !eye.stereo {
            let name = record.id_name();
            if let Some(prefix) = self.camera_suffixes.iter().find_map(|suffix| name.strip_suffix(suffix)) {
                let candidate = format!("{prefix}{}", eye.suffix);
                let scene_object = |object| engine.value(object).is_ok_and(|object| object.int("type") == 11);
                if let Some(object) = engine.collection_items(scene, "objects").map_err(render_err)?.into_iter()
                    .find(|&object| scene_object(object) && engine.value(object).is_ok_and(|v| v.id_name() == candidate))
                { return Ok(object); }
            }
            return Ok(camera);
        }
        let data = engine.ptr(camera, "data").map_err(render_err)?
            .ok_or_else(|| invalid("Stereo camera has no data", "Choose a camera object."))?;
        let optics = engine.evaluated_value(data).map_err(render_err)?;
        let left = eye.name == "left";
        let pivot = optics.int("stereo.pivot");
        // The scene bridge already poses non-spherical stereo cameras for the active view. Realtime
        // engines ignore the spherical flag, so only that case is posed here.
        let spherical = matches!(optics.int("type"),0|2|3) && optics.int("stereo.flag") & 1 != 0;
        if cycles || !spherical || (left && pivot == 0) || (!left && pivot == 1) { return Ok(camera); }
        let world = Mat4::from_cols_array(&engine.object_world_matrix(camera).map_err(render_err)?);
        let normalized = Mat4::from_cols(world.x_axis.truncate().normalize().extend(0.),
            world.y_axis.truncate().normalize().extend(0.), world.z_axis.truncate().normalize().extend(0.), world.w_axis);
        let eye_sign = if left { 1. } else { -1. };
        let distance = optics.float("stereo.interocular_distance");
        let convergence = optics.float("stereo.convergence_distance").max(1e-5);
        let factor = if pivot == 2 { 0.5 } else { 1. };
        let translate = Mat4::from_translation(Vec3::X * (-distance * factor * eye_sign));
        let mut shift = optics.float("shiftx");
        let pose = match optics.int("stereo.convergence_mode") {
            2 => {
                let angle = (0.5 * distance / convergence).atan() * eye_sign;
                let rotate = Mat4::from_rotation_y(-angle);
                if pivot == 2 { normalized * translate * rotate } else { normalized * rotate * translate * rotate }
            }
            mode => {
                if mode == 0 && optics.int("type") != 2 {
                    shift += distance / optics.float("sensor_x").max(1e-5) * optics.float("lens") / convergence * factor * eye_sign;
                }
                normalized * translate
            }
        };
        let camera_data = engine.copy_id(data).map_err(render_err)?;
        engine.apidata_animation_clear(camera_data).map_err(render_err)?;
        engine.set_f64(camera_data, "shift_x", f64::from(shift)).map_err(render_err)?;
        let temporary = engine.create_object("Stereo Render Camera", Some(camera_data)).map_err(render_err)?;
        engine.set_vec(temporary, "matrix_world", &pose.to_cols_array()).map_err(render_err)?;
        Ok(temporary)
    }
}

pub(super) fn suffix(name: &str, suffix: &str) -> String {
    if suffix.is_empty() { return name.to_owned(); }
    let at = name.rfind(['/', '\\']).map_or(0, |at| at + 1);
    let split = name[at..].rfind('.').map_or(name.len(), |dot| at + dot);
    format!("{}{suffix}{}", &name[..split], &name[split..])
}

impl Packing {
    pub fn size(self, size: [u32; 2]) -> [u32; 2] {
        match self {
            Self::Stereo { mode: 3, flags, .. } if flags & 4 == 0 => [2 * size[0], size[1]],
            Self::Stereo { mode: 4, flags, .. } if flags & 4 == 0 => [size[0], 2 * size[1]],
            _ => size,
        }
    }

    pub fn combine(self, views: &Views, images: &[passes::Products]) -> Result<RenderOutput, CommandError> {
        let Self::Stereo { mode, flags, anaglyph, interlace } = self else { unreachable!() };
        let left = &images[views.eyes.iter().position(|view| view.name == "left").expect("stereo left")].image;
        let right = &images[views.eyes.iter().position(|view| view.name == "right").expect("stereo right")].image;
        let [w, h] = [left.width, left.height];
        if [right.width, right.height] != [w, h] {
            return Err(invalid("Stereo render views have different sizes", "Use the same dimensions for both views."));
        }
        let [width, height] = self.size([w, h]);
        let frames = [left, right];
        let pixel = |image: &RenderOutput, x: u32, y: u32| {
            let i = (y * w + x) as usize;
            if image.linear.len() == image.pixel_count() { image.linear[i] }
            else { image.rgba.as_chunks::<4>().0[i].map(|channel| f32::from(channel) / 255.) }
        };
        let mut linear = Vec::with_capacity(width as usize * height as usize);
        if mode == 2 { return Err(invalid("Page-flip is not a saved stereo image format", "Choose anaglyph, interlace or a packed layout.")); }
        for y in 0..height {
            for x in 0..width {
                let p = match mode {
                    0 => {
                        let l = pixel(left, x, y);
                        let r = pixel(right, x, y);
                        let from = match anaglyph { 1 => [1, 0, 1], 2 => [0, 0, 1], _ => [0, 1, 1] };
                        let [red, green, blue] = std::array::from_fn(|i| [l, r][from[i]][i]);
                        [red, green, blue, l[3].max(r[3])]
                    }
                    1 => {
                        let parity = match interlace { 0 => h - 1 - y, 1 => x, _ => x + h - 1 - y };
                        pixel(frames[((parity as i64 ^ flags) & 1) as usize], x, y)
                    }
                    3 | 4 => {
                        let horizontal = mode == 3;
                        let (axis, output, extent) = if horizontal { (x, width, w) } else { (y, height, h) };
                        let split = output.div_ceil(2);
                        let half = usize::from(axis >= split);
                        let eye = if horizontal { half ^ usize::from(flags & 2 != 0) } else { half };
                        let local = if half == 0 { axis } else { axis - split };
                        let length = if half == 0 { split } else { output - split };
                        let source = ((local as f32 + 0.5) * extent as f32 / length as f32 - 0.5).clamp(0., (extent - 1) as f32);
                        let a = source.floor() as u32;
                        let b = (a + 1).min(extent - 1);
                        let at = |v| if horizontal { pixel(frames[eye], v, y) } else { pixel(frames[eye], x, v) };
                        glam::Vec4::from_array(at(a)).lerp(glam::Vec4::from_array(at(b)), source.fract()).to_array()
                    }
                    _ => return Err(invalid("Unknown stereo display mode", "Choose a valid stereo layout.")),
                };
                linear.push(p);
            }
        }
        Ok(RenderOutput { width, height, rgba: Vec::new(), depth: Vec::new(), linear, frame: left.frame,
            revision: left.revision, samples: left.samples, render_ms: left.render_ms + right.render_ms,
            elapsed_ms: left.elapsed_ms + right.elapsed_ms, engine: left.engine.clone(),
            preview_backend: left.preview_backend.filter(|backend| Some(*backend) == right.preview_backend) })
    }
}

mod geometry;
mod gpu;
mod light;
mod material;
mod settings;
mod trace;
mod volume;

pub use settings::{ADDON, ENGINE, Scalar, Setting, with_storm_registered};
use super::{NativeEngine, RenderOutput, Result, ShimError, snapshot_camera};
use crate::{dom::Handle, preview_raster::{Camera, Projection}};
use glam::{Mat4, Vec3, Vec4};

pub(super) fn release_gpu() { gpu::release(); }

impl NativeEngine {
    pub fn render_storm(
        &self, size: [u32; 2], view: Option<Camera>, space: Option<Handle>, viewport: bool,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<RenderOutput> {
        if !self.storm_enabled()? { return Err(ShimError::value("Hydra Storm is not enabled")); }
        let start = std::time::Instant::now();
        let [width, height] = size;
        let (snapshot, sidecar) = trace::phase("snapshot", || self.preview_snapshot_and_sidecar());
        let camera = view.map_or_else(|| snapshot_camera(&snapshot, width, height), Ok)?;
        let scene = self.value(self.active_scene()?)?;
        let settings = settings::Options::read(scene, viewport);
        let shading = space.and_then(|space| self.value(space).ok()).and_then(|space| space.field("shading"));
        let scene_world = shading.is_none_or(|v| v.int("flag") & (1 << 13) != 0);
        let scene_lights = shading.is_none_or(|v| v.int("flag") & (1 << 12) != 0);
        let clipping = space.and_then(|space| super::realtime::viewport_clipping(self, space));
        let mut materials = material::Library::new(self, &sidecar);
        let mut world = if scene_world { light::world(scene, &mut materials)? }
            else { light::studio(shading, &mut materials)? };
        if settings.lights == 0 { world = light::Dome::default(); }
        let light_limit = settings.lights.saturating_sub(usize::from(world.active()));
        let lights = if scene_lights { light::collect(&snapshot, &sidecar, light_limit) } else { Vec::new() };
        let geometry = trace::phase("geometry_and_materials", ||
            geometry::collect(&snapshot, &sidecar, &mut materials, camera, &mut cancelled))?;
        let volumes = trace::phase("volumes", ||
            volume::collect(self, &snapshot, &sidecar, &settings, viewport, &mut cancelled))?;
        let (linear, mut depth) = gpu::render(
            size, camera, clipping, settings.tiny, world, &lights, &materials, &geometry, &volumes, &mut cancelled,
        )?;
        if cancelled() { return Err(ShimError::value("render cancelled")); }
        if viewport {
            // The render AOV is window depth; viewport consumers use positive axial depth.
            let perspective = matches!(camera.projection, Projection::Perspective { .. });
            for z in &mut depth {
                *z = if *z >= 1. { f32::INFINITY } else if perspective {
                    camera.near * camera.far / (camera.far - *z * (camera.far - camera.near))
                } else { camera.near + *z * (camera.far - camera.near) };
            }
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        Ok(RenderOutput {
            width, height, rgba: Vec::new(), depth, linear,
            frame: snapshot.root_record().frame, revision: snapshot.revision(), samples: 1,
            render_ms: elapsed, elapsed_ms: elapsed, engine: ENGINE.into(),
            preview_backend: None,
        })
    }
}

fn view_projection(camera: Camera, [w, h]: [u32; 2]) -> Mat4 {
    let extent = match camera.projection {
        Projection::Perspective { vertical_fov } => (vertical_fov * 0.5).tan(),
        Projection::Orthographic { height } => height * 0.5,
    };
    let x = h as f32 / (w as f32 * camera.pixel_aspect) / extent;
    let y = extent.recip();
    let shift = camera.shift * 2.;
    let range = (camera.far - camera.near).recip();
    let proj = match camera.projection {
        Projection::Perspective { .. } => Mat4::from_cols(
            Vec4::new(x, 0., 0., 0.), Vec4::new(0., y, 0., 0.),
            Vec4::new(shift.x, shift.y, -camera.far * range, -1.),
            Vec4::new(0., 0., -camera.far * camera.near * range, 0.),
        ),
        Projection::Orthographic { .. } => Mat4::from_cols(
            Vec4::new(x, 0., 0., 0.), Vec4::new(0., y, 0., 0.), Vec4::new(0., 0., -range, 0.),
            Vec4::new(-shift.x, -shift.y, -camera.near * range, 1.),
        ),
    };
    proj * Mat4::look_at_rh(camera.eye, camera.target, camera.up)
}

fn normalize(v: [f32; 3]) -> Vec3 { Vec3::from_array(v).normalize_or_zero() }

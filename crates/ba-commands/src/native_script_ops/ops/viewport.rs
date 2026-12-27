use super::{Handle, Kind, NativeEngine, Rna, ShimError, Targets};
use ba_anim::rig::matrix::invert_m4_m4;
use ba_blend::Value;
use glam::{Mat4, Quat, Vec2, Vec3, Vec4};

const LOCK_ROTATION: i64 = 1;
const BOX_CLIP: i64 = 1 << 2;
const CLIPPING: i64 = 1 << 2;
const FLIP_X: i64 = 1 << 8;

#[derive(Clone, Copy)]
pub(super) struct Viewport {
    pub view: Mat4,
    pub window: Mat4,
    pub perspective: Mat4,
    pub inverse_view: Mat4,
    pub inverse_window: Mat4,
    pub inverse_perspective: Mat4,
    pub size: Vec2,
    pub clip_range: [f32; 2],
    pub is_perspective: bool,
    pub clip_planes: Option<[f32; 24]>,
    /// Min/max of the unrolled render frame in region pixels, for camera masks.
    pub camera_frame: Option<[Vec2; 2]>,
    pub passepartout: f32,
    pub xray: bool,
    pub camera: Option<Handle>,
    pub local_view: u16,
    layer: Option<Handle>,
    local_collections: u16,
    excluded_types: u32,
    pixel_size: f32,
}

pub(super) fn region<'a>(e: &'a NativeEngine, t: &Targets) -> Option<Value<'a>> {
    let area = e.value(t.area?).ok()?;
    if area.int("spacetype") != 1 {
        return None;
    }
    let region = if let Some(region) = t.region {
        e.value(region).ok()?
    } else {
        area.list("regionbase").filter(|r| r.int("regiontype") == 0).last()?
    };
    (region.int("regiontype") == 0).then_some(region)
}

pub(super) fn region_data<'a>(e: &'a NativeEngine, t: &Targets) -> Option<Value<'a>> {
    region(e, t)?.follow("regiondata").filter(|v| v.ty() == "RegionView3D")
}

pub(super) fn grid_spacing(e: &NativeEngine, t: &Targets) -> Rna<f32> {
    let (_, space) = t.area_space(e).ok_or_else(|| ShimError::missing("3D viewport"))?;
    let space = e.value(space)?;
    let scene = e.value(t.scene(e)?)?;
    let grid = space.float("grid");
    let units = scene.float("unit.scale_length");
    let (base, steps): (f32, &[f32]) = match scene.int("unit.system") {
        1 => (1., &[0.000001, 0.001, 0.01, 0.1, 1., 10., 100., 1000.]),
        2 => (0.3048, &[0.0000254, 0.0254, 0.3048, 0.9144, 20.1168, 201.168, 1609.344]),
        _ => (1., &[]),
    };
    if !(grid > 0. && grid.is_finite()) || !steps.is_empty() && !(units > 0. && units.is_finite()) {
        return Err(ShimError::value("invalid 3D grid scale"));
    }
    let base_grid = || if steps.is_empty() { grid } else { grid * (base / units) };
    if region_data(e, t).is_none_or(|v| !(1..=6).contains(&v.int("view"))) {
        return Ok(base_grid());
    }
    let view = Viewport::from_context(e, t)?;
    if view.is_perspective {
        return Ok(base_grid());
    }
    let cutoff = 12. / (view.size.x * view.window.x_axis.x);
    if let Some(last) = steps.last() {
        let scale = grid / units;
        return Ok(steps.iter().map(|step| step * scale).find(|&step| step > cutoff).unwrap_or(last * scale));
    }
    let subdivision = space.int("gridsubdiv").max(1) as f32;
    let scale = grid / subdivision.powi(3);
    Ok((0..8).map(|i| scale * subdivision.powi(i)).find(|&step| step > cutoff).unwrap_or(scale * subdivision.powi(7)))
}

impl Viewport {
    pub fn from_context(e: &NativeEngine, t: &Targets) -> Rna<Self> {
        Self::context_view(e, t, true)
    }

    pub fn from_authored_context(e: &NativeEngine, t: &Targets) -> Rna<Self> {
        Self::context_view(e, t, false)
    }

    fn context_view(e: &NativeEngine, t: &Targets, live: bool) -> Rna<Self> {
        let area = e.value(t.area.ok_or_else(|| ShimError::missing("3D view area"))?)?;
        let space = t.member("space_data").and_then(|h| e.value(h).ok()).filter(|v| v.ty() == "View3D")
            .or_else(|| area.list("spacedata").find(|v| v.ty() == "View3D"))
            .ok_or_else(|| ShimError::missing("SpaceView3D"))?;
        let region = region(e, t).ok_or_else(|| ShimError::missing("3D view region"))?;
        let mut view=Self::from_region(e, t, space, region)?;
        if let Some(live)=live.then(||t.member_value("viewport")).flatten() {
            let matrix=|key:&str| -> Rna<Mat4> {
                let values=live.get(key).ok_or_else(||ShimError::value(format!("viewport.{key} is required")))?;
                let cells:[f32;16]=serde::Deserialize::deserialize(values)
                    .map_err(|_|ShimError::value(format!("viewport.{key} requires 16 column-major numbers")))?;
                Ok(Mat4::from_cols_array(&cells))
            };
            let transform=matrix("view")?;
            let window=matrix("window")?;
            let size:[f32;2]=serde::Deserialize::deserialize(live.get("size").ok_or_else(||ShimError::value("viewport.size is required"))?)
                .map_err(|_|ShimError::value("viewport.size requires two numbers"))?;
            let size=Vec2::from_array(size);
            let live_view=Self::new(transform,window,window*transform,size,view.layer)?;
            if let Some(frame)=view.camera_frame.as_mut() {
                for corner in frame {*corner*=size/view.size;}
            }
            view=Self {xray:live.get("xray").and_then(serde_json::Value::as_bool).unwrap_or(view.xray),
                clip_planes:view.clip_planes,camera_frame:view.camera_frame,passepartout:view.passepartout,camera:view.camera,
                local_view:view.local_view,local_collections:view.local_collections,excluded_types:view.excluded_types,..live_view};
        }
        Ok(view)
    }

    pub fn from_region(e: &NativeEngine, t: &Targets, space: Value<'_>, region: Value<'_>) -> Rna<Self> {
        let rv = region.follow("regiondata").filter(|v| v.ty() == "RegionView3D")
            .ok_or_else(|| ShimError::missing("RegionView3D"))?;
        let size = Vec2::new(region_extent(region, "winx", "winrct.xmin", "winrct.xmax"),
            region_extent(region, "winy", "winrct.ymin", "winrct.ymax"));
        let scene = e.value(t.scene(e)?)?;
        let camera_view = rv.int("persp") == 2;
        let review=camera_view&&t.region.or_else(||t.area.and_then(|area|
            e.collection_items(area,"regions").ok()?.into_iter().find(|h|h.old()==region.old())))
            .and_then(|region|e.screen_modal(region))
            .is_some_and(|modal|matches!(&modal.data,ba_core::dom::screen_session::ScreenModalData::CaptureReview {..}));
        let camera = if camera_view&&!review { space.follow("camera").map(|v| object_handle(e, v)).transpose()? } else { None };
        let camera_record = camera.map(|h| e.evaluated_value(h)).transpose()?;
        let optics = Optics::viewport(space, rv, camera_record, size, scene);
        let mut view = saved_matrix(rv, "viewmat").or_else(|| saved_matrix(rv, "viewinv").map(|m| m.inverse()));
        let mut window = saved_matrix(rv, "winmat");
        let saved_perspective = saved_matrix(rv, "persmat").or_else(|| saved_matrix(rv, "persinv").map(|m| m.inverse()));
        if let Some(perspective) = saved_perspective {
            if let Some(window) = window {
                view.get_or_insert_with(|| window.inverse() * perspective);
            }
            if let Some(view) = view {
                window.get_or_insert_with(|| perspective * view.inverse());
            }
        }
        let view = match view {
            Some(view) => view,
            None if review => {
                let [w,x,y,z]=rv.floats("viewquat");
                let rotation=Quat::from_xyzw(x,y,z,w).normalize();
                let offset=Vec3::from_array(rv.floats("ofs"));
                let roll=Mat4::from_rotation_z(rv.float("camroll"));
                roll*Mat4::from_rotation_translation(rotation,rotation*offset)
            }
            None => view_matrix(e, space, rv, camera, scene, window.unwrap_or_else(|| optics.matrix()), !optics.orthographic)?,
        };
        let window = window.or_else(|| saved_perspective.map(|p| p * view.inverse())).unwrap_or_else(|| optics.matrix());
        let perspective = saved_perspective.unwrap_or(window * view);
        let layer = t.member("view_layer").or_else(||e.view_layer().ok()).filter(|h| h.owner() == scene.old()).or_else(|| {
            t.scene(e).ok().and_then(|s| e.collection_items(s, "view_layers").ok()).and_then(|layers| layers.into_iter().next())
        });
        let mut result = Self::new(view, window, perspective, size, layer)?;
        // Blender unprojects with the inverses it stores, which round differently from
        // inverting here; a one pixel line gesture magnifies that into visible error.
        let stored = |key, matrix: Mat4| saved_matrix(rv, key)
            .filter(|inverse| (*inverse * matrix).abs_diff_eq(Mat4::IDENTITY, 1e-2));
        if let Some(inverse) = stored("persinv", perspective) { result.inverse_perspective = inverse; }
        if let Some(inverse) = stored("viewinv", view) { result.inverse_view = inverse; }
        result.local_view = if space.ptr("localvd")!=0 {space.int("local_view_uid") as u16}else{0};
        result.local_collections=if space.int("flag")&1!=0 {space.int("local_collections_uid") as u16}else{0};
        result.excluded_types=space.int("object_type_exclude_viewport") as u32;
        let pixel = rv.float("pixsize");
        if pixel.is_finite() && pixel > 0. && saved_perspective.is_some() { result.pixel_size = pixel; }
        let shading = space.int("shading.type");
        let shading_flags = space.int("shading.flag");
        result.xray = match shading { 2 => shading_flags & (1 << 8) != 0, 3 => shading_flags & (1 << 1) != 0, _ => false };
        if matches!(shading, 2 | 3) {
            let planes = rv.floats::<24>("clip");
            if rv.int("rflag") & CLIPPING != 0 && planes.iter().any(|&value| value != 0.) {
                result.clip_planes = Some(planes);
            } else if view_lock(rv) & BOX_CLIP != 0 {
                result.clip_planes = t.area.and_then(|h|e.value(h).ok()).and_then(quad_clip_planes);
            }
        }
        if camera_record.is_some()||review {
            let base = camera_record.map_or_else(||Optics::base(space),|camera|Optics::camera(camera,Optics::base(space)));
            let render = render_size(scene)?;
            let mut unrolled = optics;
            unrolled.roll = 0.;
            unrolled.flipped = false;
            unrolled.set_plane(size, render.y / render.x);
            let mut full = base;
            full.set_plane(render, render.y / render.x);
            let extent = unrolled.max - unrolled.min;
            let mut frame = [(full.min - unrolled.min) / extent * size, (full.max - unrolled.min) / extent * size];
            if optics.flipped {
                (frame[0].x, frame[1].x) = (size.x - frame[1].x, size.x - frame[0].x);
            }
            result.camera_frame = Some(frame);
            if review {result.passepartout=0.99;}
            else if space.int("flag2") & (1 << 19) != 0
                && let Some(data) = camera_record.and_then(|v|v.follow("data")).filter(|v| v.ty() == "Camera")
                && data.int("flag") & 4 != 0
            {
                result.passepartout = field_float(data, "passepartout_alpha", "passepartalpha");
            }
        }
        result.camera = camera;
        Ok(result)
    }

    /// Render projection without viewport zoom, roll or pan.
    pub fn render_camera(e: &NativeEngine, scene: Value<'_>) -> Rna<Self> {
        let (_, corrected) = render_dimensions(scene)?;
        let percent=scene.int("r.size");
        let size=Vec2::new((scene.int("r.xsch")*percent/100) as f32,(scene.int("r.ysch")*percent/100) as f32);
        Self::camera_projection(e, scene, size, corrected)
    }

    pub(super) fn camera_for_image(e: &NativeEngine, scene: Value<'_>, [w, h]: [u32; 2]) -> Rna<Self> {
        let size = Vec2::new(w as f32, h as f32);
        Self::camera_projection(e, scene, size, size)
    }

    fn camera_projection(e: &NativeEngine, scene: Value<'_>, size: Vec2, corrected: Vec2) -> Rna<Self> {
        let camera = scene_camera(scene).ok_or_else(|| ShimError::missing("render camera"))?;
        let camera = object_handle(e, camera)?;
        let record = e.evaluated_value(camera)?;
        let mut optics = Optics::camera(record, Optics::default());
        if record.follow("data").is_some_and(|data| data.ty() == "Camera" && data.int("type") > 1) {
            return Err(ShimError::unsupported("nonlinear render camera projection"));
        }
        optics.set_plane(corrected, corrected.y / corrected.x);
        let view = camera_transform(e, camera, 0., false)?;
        let window = optics.matrix();
        let mut result = Self::new(view, window, window * view, size, e.view_layer().ok())?;
        result.camera = Some(camera);
        result.camera_frame = Some([Vec2::ZERO, size]);
        Ok(result)
    }

    fn new(view: Mat4, window: Mat4, perspective: Mat4, size: Vec2, layer: Option<Handle>) -> Rna<Self> {
        if size.min_element() <= 0. {
            return Err(ShimError::value("singular 3D viewport"));
        }
        // The perspective ray subtracts the view origin from a point just
        // past the near plane, amplifying rounding in both inverses.
        let [Some(inverse_view), Some(inverse_window), Some(inverse_perspective)] =
            [view, window, perspective].map(invert_m4_m4)
        else { return Err(ShimError::value("singular 3D viewport")); };
        let r = perspective.transpose();
        let pixel_size = 2. / (r.x_axis.truncate().length().min(r.y_axis.truncate().length()) * size.max_element());
        // The projective term distinguishes perspective from an affine window.
        // Recovering the window from two float matrices can leave noise in w.w.
        let is_perspective = window.z_axis.w.abs() > window.w_axis.w.abs();
        let clip_range = [-1., 1.].map(|z| -inverse_window.project_point3(Vec3::new(0., 0., z)).z);
        Ok(Self { view, window, perspective, inverse_view, inverse_window, inverse_perspective,
            size, clip_range, is_perspective, clip_planes: None, camera_frame: None, passepartout: 0., xray: false,
            camera: None, local_view: 0, local_collections: 0, excluded_types: 0, layer, pixel_size })
    }

    pub fn clip(&self, position: Vec3) -> Vec4 { self.perspective * position.extend(1.) }

    /// Projects to region coordinates and normalized device depth; offscreen XY is retained.
    pub fn project_depth(&self, position: Vec3) -> Option<Vec3> {
        let q = self.clip(position);
        if q.w <= f32::EPSILON || !q.is_finite() { return None; }
        let p = q.truncate() / q.w;
        Some(((p.truncate() + Vec2::ONE) * self.size * 0.5).extend(p.z))
    }

    pub fn project(&self, position: Vec3) -> Option<Vec2> { self.project_depth(position).map(Vec3::truncate) }

    pub fn unproject(&self, pixel: Vec2, depth: f32) -> Vec3 {
        self.inverse_perspective.project_point3((pixel / self.size * 2. - Vec2::ONE).extend(depth))
    }

    pub(super) fn perspective_view_vector(&self, pixel: Vec2) -> Vec3 {
        let p = 2. * (pixel / self.size) - Vec2::ONE;
        let m = self.inverse_perspective;
        let h = ((m.x_axis * p.x + m.y_axis * p.y) + m.z_axis * -0.5) + m.w_axis;
        // Divide each component before subtracting the eye, as view3d does.
        // Multiplying by a reciprocal loses the last bits of narrow gestures.
        let w = h.w.abs();
        (Vec3::new(h.x / w, h.y / w, h.z / w) - self.inverse_view.w_axis.truncate()).normalize_or_zero()
    }

    /// The two endpoints of the visible ray segment (near and far world positions).
    pub fn ray(&self, pixel: Vec2) -> Option<(Vec3, Vec3)> {
        // Blender's `ED_view3d_win_to_vector` from the eye: unprojecting the far plane
        // of a perspective view loses most of the pixel's precision.
        let (a, b) = if self.is_perspective {
            let origin = self.inverse_view.w_axis.truncate();
            let direction = self.perspective_view_vector(pixel);
            (origin + direction * self.clip_range[0], origin + direction * self.clip_range[1])
        } else {
            (self.unproject(pixel, -1.), self.unproject(pixel, 1.))
        };
        (a.is_finite() && b.is_finite()).then_some((a, b))
    }

    /// Intersect the near/far segment with the region's additional clipping planes.
    pub fn clipped_ray(&self,pixel:Vec2)->Option<(Vec3,Vec3)> {
        let (a,b)=self.ray(pixel)?;
        self.clip_segment(a,b)
    }

    pub fn clip_segment(&self,a:Vec3,b:Vec3)->Option<(Vec3,Vec3)> {
        let Some(planes)=self.clip_planes else {return Some((a,b));};
        let (mut entry,mut exit)=(0_f32,1_f32);
        for plane in planes.chunks_exact(4).map(Vec4::from_slice) {
            let (x,y)=(plane.dot(a.extend(1.)),plane.dot(b.extend(1.)));
            if x<0. {
                if y<0. {return None;}
                entry=entry.max(x/(x-y));
            } else if y<0. {
                exit=exit.min(x/(x-y));
            }
        }
        (entry<=exit).then(||(a.lerp(b,entry),a.lerp(b,exit)))
    }

    pub fn world_at(&self, pixel: Vec2, reference: Vec3) -> Vec3 {
        let q = self.clip(reference);
        self.unproject(pixel, q.z / q.w)
    }

    pub fn pixel(&self, point: Vec3) -> f32 { (self.clip(point).w * self.pixel_size).abs() }

    pub fn clipped(&self, point: Vec3) -> bool {
        self.clip_planes.is_some_and(|planes| planes.chunks_exact(4).any(|p| Vec4::from_slice(p).dot(point.extend(1.)) < 0.))
    }

    pub fn view_layer(&self) -> Option<Handle> { self.layer }

    /// Local view and collection bits and the object types this view hides, for scene ray casts.
    pub fn view_visibility(&self) -> Option<([u16; 2], u32)> {
        Some(([self.local_view, self.local_collections], self.excluded_types))
    }

    pub fn visible(&self, e: &NativeEngine, point: Vec3) -> Rna<bool> {
        self.visibility(point, |origin, delta| {
            let Some(layer) = self.layer else { return Ok(true); };
            Ok(e.scene_ray_cast_layer_view(layer, self.view_visibility(), origin.to_array(), delta.to_array(), delta.length())?.is_none())
        })
    }

    pub fn visible_edit(&self,e:&NativeEngine,point:Vec3)->Rna<bool> {
        self.visibility(point,|origin,delta|{
            let Some(layer)=self.layer else {return Ok(true);};
            Ok(e.scene_ray_cast_edit_view(layer,self.view_visibility(),origin.to_array(),delta.to_array(),delta.length())?.is_none())
        })
    }

    /// Object-only depth pass used by tools such as particle edit.
    pub fn visible_on(&self, e: &NativeEngine, object: Handle, world_to_object: Mat4, point: Vec3) -> Rna<bool> {
        self.visibility(point, |origin, delta| {
            let origin = world_to_object.transform_point3(origin);
            let delta = world_to_object.transform_vector3(delta);
            Ok(!e.object_ray_cast(object, origin.to_array(), delta.to_array(), delta.length())?.0)
        })
    }

    fn visibility(&self, point: Vec3, test: impl FnOnce(Vec3, Vec3) -> Rna<bool>) -> Rna<bool> {
        let Some(screen) = self.project_depth(point) else { return Ok(false); };
        if self.clipped(point) || !(-1. ..=1.).contains(&screen.z)
            || screen.truncate().cmplt(Vec2::ZERO).any() || screen.truncate().cmpge(self.size).any() {
            return Ok(false);
        }
        if self.xray { return Ok(true); }
        let mut origin = self.unproject(screen.truncate(), -1.);
        if let Some(planes) = self.clip_planes {
            let from = origin.extend(1.);
            let to = point.extend(1.);
            let mut entry = 0_f32;
            for plane in planes.chunks_exact(4).map(Vec4::from_slice) {
                let d0 = plane.dot(from);
                if d0 < 0. { entry = entry.max(d0 / (d0 - plane.dot(to))); }
            }
            origin = origin.lerp(point, entry);
        }
        let delta = point - origin;
        let distance = delta.length();
        let bias = (self.pixel(point) * 0.01).max(point.abs().max_element() * f32::EPSILON * 8.);
        if distance <= bias || !distance.is_finite() { return Ok(true); }
        test(origin, delta * (1. - bias / distance))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovered_perspective_window_rays_share_the_view_origin() {
        let mut window = Mat4::perspective_rh_gl(0.8, 1.6, 0.01, 1000.);
        window.w_axis.w = 1.2e-6;
        let size = Vec2::new(1600., 1000.);
        let view = Viewport::new(Mat4::IDENTITY, window, window, size, None).unwrap();
        for pixel in [size * 0.5, size * 0.75] {
            let (near, far) = view.ray(pixel).unwrap();
            assert!(near.normalize().dot(far.normalize()) > 0.99999);
        }
    }

    #[test]
    fn perspective_ray_matches_blender_on_wide_clip_range_grid() {
        let transform = Mat4::from_cols_array(&[
            0.4100284, -0.40174258, 0.81882834, 0.,
            0.91197646, 0.19364342, -0.36166495, 0.,
            -0.013264662, 0.8950449, 0.4457789, 0.,
            0.050467845, 4.0745363e-10, -18.388048, 1.,
        ]);
        let window = Mat4::from_cols_array(&[
            1.3888888, 0., 0., 0., 0., 2.291521, 0., 0.,
            0., 0., -1.00002, -1., 0., 0., -0.0200002, 0.,
        ]);
        let view = Viewport::new(transform, window, window * transform, Vec2::new(1574., 954.), None).unwrap();
        let (near, far) = view.ray(Vec2::new(790., 477.)).unwrap();
        let ray = far - near;
        let hit = near - ray * (near.z / ray.z);
        // The stroke footprint was measured on a flat Blender grid.
        assert!(hit.distance(Vec3::new(-0.004578, 0.001770, 0.)) < 0.00015, "{hit:?}");
    }
}

fn saved_matrix(rv: Value<'_>, key: &str) -> Option<Mat4> {
    let value = Mat4::from_cols_array(&rv.floats(key));
    (value.is_finite() && value.determinant() != 0.).then_some(value)
}

fn view_lock(rv: Value<'_>) -> i64 { rv.int("viewlock") | rv.int("runtime_viewlock") }

fn quad_clip_planes(area: Value<'_>) -> Option<[f32; 24]> {
    let mut size = Vec3::ZERO;
    let mut offset = Vec3::ZERO;
    for region in area.list("regionbase").filter(|r| r.int("regiontype") == 0) {
        let Some(rv) = region.follow("regiondata").filter(|rv| view_lock(*rv) & BOX_CLIP != 0) else { continue; };
        let width = region_extent(region, "winx", "winrct.xmin", "winrct.xmax");
        let height = region_extent(region, "winy", "winrct.ymin", "winrct.ymax");
        if width <= 0. || height <= 0. { continue; }
        let scale = rv.float("dist") / width.max(height);
        let ofs = Vec3::from_array(rv.floats("ofs"));
        if matches!(rv.int("view"), 5 | 6) {
            size.x = width * scale;
            size.y = height * scale;
            offset.x = ofs.x;
            offset.y = ofs.y;
        } else if matches!(rv.int("view"), 1 | 2) {
            size.z = height * scale;
            offset.z = ofs.z;
        }
    }
    if size.min_element() <= 0. { return None; }
    let lo = -offset - size;
    let hi = -offset + size;
    Some([1., 0., 0., -lo.x, -1., 0., 0., hi.x,
          0., 1., 0., -lo.y, 0., -1., 0., hi.y,
          0., 0., 1., -lo.z, 0., 0., -1., hi.z])
}

fn region_extent(region: Value<'_>, extent: &str, min: &str, max: &str) -> f32 {
    let extent = region.int(extent);
    if extent > 0 { extent as f32 } else { (region.int(max) - region.int(min) + 1) as f32 }
}

fn object_handle(e: &NativeEngine, object: Value<'_>) -> Rna<Handle> { e.find(Kind::Object, object.id_name()) }

fn field_float(value: Value<'_>, field: &str, old: &str) -> f32 {
    value.field(field).or_else(|| value.field(old)).map_or(0., |value| value.float(""))
}

fn scene_camera(scene: Value<'_>) -> Option<Value<'_>> {
    let camera=scene.follow("camera");
    if scene.int("r.mode")&(1<<12)!=0 {return camera;}
    let frame=scene.int("r.cfra");
    let (mut first,mut last)=(None,None);
    for marker in scene.list("markers") {
        let Some(c)=marker.follow("camera").filter(|c|c.int("visibility_flag")&4==0) else {continue;};
        let at=marker.int("frame");
        if at==frame {return Some(c);}
        if at<frame && last.is_none_or(|(i,_)|at>i) {last=Some((at,c));}
        if first.is_none_or(|(i,_)|at<i) {first=Some((at,c));}
    }
    last.or(first).map(|(_,c)|c).or(camera)
}

fn render_dimensions(scene: Value<'_>) -> Rna<(Vec2, Vec2)> {
    let size = Vec2::new(scene.int("r.xsch") as f32, scene.int("r.ysch") as f32);
    let corrected = size * Vec2::new(1., scene.float("r.yasp") / scene.float("r.xasp"));
    if !corrected.is_finite() || corrected.min_element() <= 0. {
        return Err(ShimError::value("invalid render resolution or pixel aspect"));
    }
    Ok((size, corrected))
}

fn render_size(scene: Value<'_>) -> Rna<Vec2> { render_dimensions(scene).map(|(_, corrected)| corrected) }

#[derive(Clone, Copy)]
struct Optics {
    orthographic: bool,
    lens: f32,
    ortho_scale: f32,
    near: f32,
    far: f32,
    sensor: Vec2,
    fit: i64,
    shift: Vec2,
    offset: Vec2,
    zoom: f32,
    roll: f32,
    flipped: bool,
    min: Vec2,
    max: Vec2,
}

impl Default for Optics {
    fn default() -> Self {
        Self { orthographic: false, lens: 35., ortho_scale: 0., near: 0.1, far: 100.,
            sensor: Vec2::new(36., 24.), fit: 0, shift: Vec2::ZERO, offset: Vec2::ZERO,
            zoom: 1., roll: 0., flipped: false, min: Vec2::ZERO, max: Vec2::ZERO }
    }
}

impl Optics {
    fn base(space: Value<'_>) -> Self {
        Self { lens: space.float("lens"), near: space.float("clip_start"), far: space.float("clip_end"), ..Self::default() }
    }

    fn camera(object: Value<'_>, mut optics: Self) -> Self {
        if let Some(camera) = object.follow("data").filter(|v| v.ty() == "Camera") {
            optics.orthographic = camera.int("type") == 1;
            optics.lens = camera.float("lens");
            optics.ortho_scale = camera.float("ortho_scale");
            optics.shift = Vec2::new(camera.float("shiftx"), camera.float("shifty"));
            optics.sensor = Vec2::new(camera.float("sensor_x"), camera.float("sensor_y"));
            optics.fit = camera.int("sensor_fit");
            optics.near = field_float(camera, "clip_start", "clipsta");
            optics.far = field_float(camera, "clip_end", "clipend");
        } else if let Some(light) = object.follow("data").filter(|v| v.ty() == "Light") {
            let lens = 16. / (light.float("spotsize") * 0.5).tan();
            optics.lens = if lens.is_finite() && lens != 0. { lens } else { 35. };
        } else {
            optics.lens = 35.;
        }
        optics
    }

    fn viewport(space: Value<'_>, rv: Value<'_>, camera: Option<Value<'_>>, size: Vec2, scene: Value<'_>) -> Self {
        let mut optics = Self::base(space);
        let aspect = if rv.int("persp") == 2 {
            if let Some(camera) = camera { optics = Self::camera(camera, optics); }
            let factor = (std::f32::consts::SQRT_2 + rv.float("camzoom") / 50.).powi(2) * 0.25;
            optics.shift *= factor;
            optics.offset = Vec2::new(rv.float("camdx"), rv.float("camdy")) * (2. * factor);
            optics.zoom = factor.recip();
            optics.roll = rv.float("camroll");
            optics.flipped = rv.int("rflag") & FLIP_X != 0;
            render_size(scene).ok().map_or(size.y / size.x, |render| render.y / render.x)
        } else {
            optics.zoom = 2.;
            if rv.int("persp") == 0 {
                optics.orthographic = true;
                optics.far *= 0.5;
                optics.near = -optics.far;
                optics.ortho_scale = rv.float("dist") * optics.sensor.x / optics.lens;
            }
            size.y / size.x
        };
        optics.set_plane(size, aspect);
        optics
    }

    fn set_plane(&mut self, size: Vec2, aspect: f32) {
        self.far = self.far.max(self.near + 1e-3);
        let frame_x = size.x.min(size.y / aspect);
        let viewfac = if self.fit == 2 || self.fit == 0 && aspect > 1. { frame_x * aspect } else { frame_x };
        let span = if self.orthographic { self.ortho_scale.max(1e-9) } else {
            let sensor = if self.fit == 2 { self.sensor.y } else { self.sensor.x };
            sensor * self.near / self.lens.max(1e-9)
        };
        let units = span / viewfac * self.zoom;
        let offset = self.shift * viewfac + size * self.offset;
        let (sin, cos) = self.roll.sin_cos();
        let offset = Vec2::new((cos * offset.x - sin * offset.y) * if self.flipped { -1. } else { 1. },
            sin * offset.x + cos * offset.y);
        self.min = (offset - size * 0.5) * units;
        self.max = (offset + size * 0.5) * units;
    }

    fn matrix(self) -> Mat4 {
        let (lo, hi, near, far) = (self.min, self.max, self.near, self.far);
        if self.orthographic { return Mat4::orthographic_rh_gl(lo.x, hi.x, lo.y, hi.y, near, far); }
        let (d, s, z) = (hi - lo, hi + lo, far - near);
        Mat4::from_cols(Vec4::new(2. * near / d.x, 0., 0., 0.), Vec4::new(0., 2. * near / d.y, 0., 0.),
            Vec4::new(s.x / d.x, s.y / d.y, -(far + near) / z, -1.), Vec4::new(0., 0., -2. * far * near / z, 0.))
    }
}

pub(super) fn offscreen_matrices(
    e: &NativeEngine, t: &Targets, space: Value<'_>, region: Value<'_>, size: Vec2,
) -> Rna<(Mat4, Mat4, [f32; 2], bool)> {
    let rv = region.follow("regiondata").filter(|v| v.ty() == "RegionView3D")
        .ok_or_else(|| ShimError::missing("RegionView3D"))?;
    let scene = e.value(t.scene(e)?)?;
    let camera = if rv.int("persp") == 2 {
        space.follow("camera").map(|v| object_handle(e, v)).transpose()?
    } else { None };
    let optics = if let Some(camera) = camera {
        let mut optics = Optics::camera(e.evaluated_value(camera)?, Optics::base(space));
        let aspect = scene.float("r.yasp") / scene.float("r.xasp").max(1e-6);
        let size = Vec2::new(size.x, size.y * aspect.max(1e-6));
        optics.set_plane(size, size.y / size.x);
        optics
    } else {
        Optics::viewport(space, rv, None, size, scene)
    };
    // Offscreen drawing recalculates both matrices; the saved region matrices
    // may still describe a different size or the orientation before a view edit.
    let projection = optics.matrix();
    let view = view_matrix(e, space, rv, camera, scene, projection, !optics.orthographic)?;
    Ok((projection, view, [optics.near, optics.far], optics.orthographic))
}

pub(super) fn camera_transform(e: &NativeEngine, camera: Handle, roll: f32, flipped: bool) -> Rna<Mat4> {
    let world = Mat4::from_cols_array(&e.object_world_matrix(camera)?);
    let rigid = Mat4::from_cols(world.x_axis.normalize_or_zero(), world.y_axis.normalize_or_zero(),
        world.z_axis.normalize_or_zero(), world.w_axis) * Mat4::from_rotation_z(-roll);
    let view = rigid.inverse();
    Ok(if flipped { Mat4::from_scale(Vec3::new(-1., 1., 1.)) * view } else { view })
}

fn axis_rotation(rv: Value<'_>) -> Option<Quat> {
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let rows = [[k,-k,0.,0.],[0.,0.,-k,-k],[0.5,-0.5,0.5,0.5],[0.5,-0.5,-0.5,-0.5],
        [1.,0.,0.,0.],[0.,-1.,0.,0.]];
    let [w,x,y,z] = *rows.get(usize::try_from(rv.int("view") - 1).ok()?)?;
    Some(Quat::from_rotation_z(rv.int("view_axis_roll") as f32 * std::f32::consts::FRAC_PI_2) * Quat::from_xyzw(x,y,z,w))
}

fn view_matrix(e: &NativeEngine, space: Value<'_>, rv: Value<'_>, camera: Option<Handle>, scene: Value<'_>, window: Mat4, perspective: bool) -> Rna<Mat4> {
    let mode = rv.int("persp");
    if let Some(camera) = camera { return camera_transform(e, camera, rv.float("camroll"), rv.int("rflag") & FLIP_X != 0); }
    let [w, x, y, z] = rv.floats("viewquat");
    let saved = Quat::from_xyzw(x, y, z, w);
    let rotation = if view_lock(rv) & LOCK_ROTATION != 0 {
        axis_rotation(rv).unwrap_or(saved)
    } else { saved };
    if !rotation.is_finite() || rotation.length_squared() == 0. {
        return Err(ShimError::missing("saved viewport orientation"));
    }
    let mut view = Mat4::from_quat(rotation.normalize());
    let distance = rv.float("dist");
    if mode != 0 { view.w_axis.z -= distance; }
    if mode == 2 { return Ok(view); }
    let locked_center = if let Some(object) = space.follow("ob_center") {
        let object = object_handle(e, object)?;
        let world = Mat4::from_cols_array(&e.object_world_matrix(object)?);
        let bone = space.string("ob_center_bone");
        if bone.is_empty() { Some(world.w_axis.truncate()) } else {
            let pose = e.evaluated_value(object)?.follow("pose");
            Some(pose.and_then(|p| p.list("chanbase").find(|ch| ch.string("name") == bone))
                .map_or(world.w_axis.truncate(), |ch| world.transform_point3(Mat4::from_cols_array(&ch.floats("pose_mat")).w_axis.truncate())))
        }
    } else if space.int("ob_center_cursor") != 0 { Some(Vec3::from_array(scene.floats("cursor.location"))) }
    else { None };
    let offset = locked_center.map_or_else(|| Vec3::from_array(rv.floats("ofs")), |center| -center);
    view.w_axis += view.transform_vector3(offset).extend(0.);
    if locked_center.is_some() {
        let screen_offset = Vec2::from_array(rv.floats("ofs_lock")) * if perspective { distance } else { 1. };
        let offset = (window * view).inverse().transform_vector3(screen_offset.extend(0.));
        view.w_axis += view.transform_vector3(offset).extend(0.);
    }
    Ok(view)
}

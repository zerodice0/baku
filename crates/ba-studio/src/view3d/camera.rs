use super::transport::Scene;
use egui::{Pos2, Rect, Vec2, pos2};
use glam::{Mat4, Quat, Vec3};
use serde_json::{Value, json};

pub(super) struct Orbit {
    pub center: Vec3,
    pub rotation: Quat,
    pub distance: f32,
    pub orthographic: bool,
    pub near: f32,
    pub far: f32,
    pub fov: f32,
    pub camera: bool,
}

impl Default for Orbit {
    fn default() -> Self {
        let world = Mat4::look_at_rh(Vec3::new(7.5, -7.5, 5.0), Vec3::ZERO, Vec3::Z).inverse();
        Self { center: Vec3::ZERO, rotation: Quat::from_mat4(&world), distance: 10.0, orthographic: false,
            near: 0.01, far: 10_000.0, fov: 42.0_f32.to_radians(), camera: false }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Camera {
    pub view: Mat4,
    pub projection: Mat4,
    pub vp: Mat4,
    pub inverse: Mat4,
    pub eye: Vec3,
    pub rect: Rect,
    pub orthographic: bool,
}

impl Orbit {
    pub fn load(&mut self,view:ba_ui_rpc::bku2::viewport::SavedView) {
        let [w,x,y,z]=view.rotation;
        let rotation=Quat::from_xyzw(x,y,z,w);
        if rotation.is_finite() && rotation.length_squared()>f32::EPSILON {self.rotation=rotation.normalize().conjugate();}
        let center=-Vec3::from_array(view.offset);
        if center.is_finite() {self.center=center;}
        if view.distance>0.0 && view.distance.is_finite() {self.distance=view.distance;}
        if view.lens>0.0 && view.lens.is_finite() {self.fov=2.0*(36.0/view.lens).atan();}
        let [near,far]=view.clip;
        if near>0.0 && far>near && far.is_finite() {self.near=near;self.far=far;}
        self.orthographic=view.perspective==0;
        self.camera=view.perspective==2;
    }

    pub fn camera(&self, rect: Rect, scene: &Scene) -> Camera {
        let aspect = (rect.width() / rect.height()).max(f32::EPSILON);
        let tangent=(self.fov*0.5).tan()/aspect.max(1.0);
        let half = self.distance*tangent;
        let eye = self.center + self.rotation * Vec3::Z * self.distance;
        let matrix = Mat4::from_rotation_translation(self.rotation, eye);
        let (world, orthographic, projection) = match scene.camera.as_ref().filter(|_| self.camera) {
            Some(cam) if cam.flags & 1 != 0 => {
                let x = 0.5 * cam.ortho_scale;
                let y = x / aspect;
                (Mat4::from_cols_array(&cam.matrix_world), true, Mat4::orthographic_rh(-x, x, -y, y, cam.clip_start, cam.clip_end))
            }
            Some(cam) => {
                let vertical = 2.0 * (cam.sensor_width_mm / (2.0 * cam.lens_mm * aspect)).atan();
                (Mat4::from_cols_array(&cam.matrix_world), false, Mat4::perspective_rh(vertical, aspect, cam.clip_start, cam.clip_end))
            }
            None if self.orthographic => (matrix, true, Mat4::orthographic_rh(-half * aspect, half * aspect, -half, half, self.near, self.far)),
            None => (matrix, false, Mat4::perspective_rh(2.0*tangent.atan(), aspect, self.near, self.far)),
        };
        let view = world.inverse();
        let vp = projection * view;
        Camera { view, projection, vp, inverse: vp.inverse(), eye: world.w_axis.truncate(), rect, orthographic }
    }

    /// Blender's overlapping headers hide rows of the canvas without moving
    /// its projection. Re-express that projection in the visible clip rect.
    pub fn clipped_camera(&self, canvas: Rect, clip: Rect, scene: &Scene) -> Camera {
        let mut camera=self.camera(canvas,scene);
        if canvas!=clip {
            let scale=canvas.size()/clip.size();
            let center=(canvas.center()-clip.center())*2.0/clip.size();
            let fit=Mat4::from_scale_rotation_translation(
                Vec3::new(scale.x,scale.y,1.0),Quat::IDENTITY,Vec3::new(center.x,-center.y,0.0),
            );
            camera.projection=fit*camera.projection;
            camera.vp=camera.projection*camera.view;
            camera.inverse=camera.vp.inverse();
            camera.rect=clip;
        }
        camera
    }

    pub fn orbit(&mut self, delta: Vec2) {
        self.camera = false;
        self.rotation = (Quat::from_rotation_z(-delta.x * 0.007) * self.rotation * Quat::from_rotation_x(-delta.y * 0.007)).normalize();
    }

    pub fn pan(&mut self, delta: Vec2, size: Vec2) {
        self.camera = false;
        let scale = self.distance * (self.fov * 0.5).tan() * 2.0 / size.x.max(size.y).max(1.0);
        self.center += self.rotation * Vec3::new(-delta.x * scale, delta.y * scale, 0.0);
    }

    pub fn zoom(&mut self, delta: f32) {
        self.camera = false;
        self.distance = (self.distance * (-delta * 0.0025).exp()).clamp(self.near * 2.0, self.far * 0.9);
    }

    pub fn dolly(&mut self, delta:f32) {
        self.camera=false;
        if self.orthographic {self.zoom(-4.0*delta);}
        else {self.center+=self.rotation*Vec3::Z*(self.distance*delta*0.01);}
    }

    pub fn axis(&mut self, direction: Vec3) {
        self.camera = false;
        self.orthographic = true;
        let up = if direction.z.abs() > 0.9 { Vec3::Y } else { Vec3::Z };
        self.rotation = Quat::from_mat4(&Mat4::look_at_rh(direction, Vec3::ZERO, up).inverse());
    }

    pub fn grid_plane(&self) -> usize {
        let direction = (self.rotation * Vec3::Z).abs();
        if self.orthographic && !self.camera {
            if direction.x > 0.999 { return 0; }
            if direction.y > 0.999 { return 1; }
        }
        2
    }
}

impl Camera {
    pub fn project(self, p: Vec3) -> Option<Pos2> {
        let q = self.vp * p.extend(1.0);
        if q.w <= f32::EPSILON || !q.is_finite() { return None; }
        let p = q.truncate() / q.w;
        if !(0.0..=1.0).contains(&p.z) { return None; }
        Some(pos2(self.rect.center().x + p.x * self.rect.width() * 0.5,
            self.rect.center().y - p.y * self.rect.height() * 0.5))
    }

    pub fn unproject(self, pos: Pos2, depth: f32) -> Vec3 {
        let x = 2.0 * (pos.x - self.rect.left()) / self.rect.width() - 1.0;
        let y = 2.0 * (self.rect.bottom() - pos.y) / self.rect.height() - 1.0;
        self.inverse.project_point3(Vec3::new(x, y, depth))
    }

    pub fn at_depth(self, pos: Pos2, origin: Vec3) -> Vec3 {
        self.unproject(pos, self.vp.project_point3(origin).z)
    }

    pub fn region(self, pos: Pos2) -> [i32; 2] {
        [(pos.x - self.rect.left()).round() as i32, (self.rect.bottom() - pos.y).round() as i32]
    }

    pub fn context(self) -> Value {
        let view=self.stroke_view();
        json!({"view":view.view,"window":view.projection,"size":view.size})
    }

    pub(super) fn stroke_view(self)->ba_ui_rpc::bku2::transform::StrokeView {
        let open_gl=Mat4::from_cols_array(&[1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,2.,0., 0.,0.,-1.,1.]);
        ba_ui_rpc::bku2::transform::StrokeView {view:self.view.to_cols_array(),projection:(open_gl*self.projection).to_cols_array(),
            size:[self.rect.width(),self.rect.height()]}
    }
}

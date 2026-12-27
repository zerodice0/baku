use super::*;
use super::super::viewport::{self, Viewport};
use glam::{Mat4, Quat, Vec2};

fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).filter(|&(ty, _)| ty == 1).map(|(_, h)| h)
}

pub(super) fn active_tool<'a>(e: &'a NativeEngine, t: &Targets, mode: i64) -> Option<ba_blend::Value<'a>> {
    let view3d = e.value(space(e, t)?).ok()?;
    if view3d.int("gizmo_flag") & 9 != 0 { return None; }
    let workspace = if let Some(h) = t.member("workspace") {
        e.value(h).ok()?
    } else {
        e.value(t.member("window")?).ok()?.follow("workspace_hook")?.follow("active")?
    };
    workspace.list("tools").find(|tool| tool.int("space_type") == 1 && tool.int("mode") == mode)
}

fn region_view(e: &NativeEngine, t: &Targets) -> bool {
    region_data(e,t).is_some()
}

pub(super) fn edit_view_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e, t, mode) && space(e, t).is_some()
}

pub(super) fn view_region_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    region_view(e, t)
}

pub(super) fn edit_region_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e, t, mode) && region_view(e, t)
}

pub(in super::super) fn mouse(t: &Targets, end: bool) -> Option<Vec2> {
    let event = t.member_value("event")?;
    let (x, y) = if end { ("end_mouse_region_x", "end_mouse_region_y") } else { ("mouse_region_x", "mouse_region_y") };
    let point = Vec2::new(event.get(x)?.as_f64()? as f32, event.get(y)?.as_f64()? as f32);
    point.is_finite().then_some(point)
}

pub(in super::super) fn region_data<'a>(e:&'a NativeEngine,t:&Targets) -> Option<ba_blend::Value<'a>> {
    viewport::region_data(e,t)
}

pub(in super::super) fn view_up(e:&NativeEngine,t:&Targets) -> Vec3 {
    region_data(e,t).map_or(Vec3::Z,|r| {
        let m=r.floats::<8>("viewinv");
        let y=Vec3::new(m[4],m[5],m[6]);
        y.try_normalize().unwrap_or_else(|| {
            let [w,x,y,z]=r.floats::<4>("viewquat");
            let q=Quat::from_xyzw(x,y,z,w);
            if q.length_squared()>0. { q.normalize().conjugate()*Vec3::Y } else { Vec3::Y }
        })
    })
}

pub(super) struct ViewClip {
    planes: Option<[glam::Vec4;4]>,
    pub local_view: i64,
}

impl ViewClip {
    pub(super) fn read(e:&NativeEngine,t:&Targets) -> Rna<Self> {
        let view=space(e,t).map(|h| e.value(h)).transpose()?;
        let region=region_data(e,t);
        let planes=region.filter(|r| r.int("rflag")&4!=0 && r.ptr("clipbb")!=0
            && view.is_some_and(|v| matches!(v.int("shading.type"),2|3)))
            .map(|r| {
                let planes=r.floats::<16>("clip");
                std::array::from_fn(|i| glam::Vec4::from_slice(&planes[4*i..4*i+4]))
            });
        Ok(Self {planes, local_view:view.map_or(0,|v| v.int("local_view_uid"))})
    }

    pub(super) fn contains(&self,p:Vec3) -> bool {
        self.planes.as_ref().is_none_or(|planes| planes.iter().all(|v| v.dot(p.extend(1.))>0.))
    }

    pub(super) fn ray_segment(&self,projection:&Projection,xy:Vec2) -> Option<(Vec3,Vec3,f32)> {
        let (origin,direction)=projection.ray(xy);
        let q=projection.matrix*origin.extend(1.);
        let w=projection.matrix*direction.extend(0.);
        let mut start=0.0f32;
        let mut end=f32::MAX;
        let mut intersect=|at:f32, slope:f32| {
            if slope>0. {start=start.max(-at/slope);}
            else if slope<0. {end=end.min(-at/slope);}
            else if at<0. {return false;}
            start<=end
        };
        if !intersect(q.w+q.z,w.w+w.z) || !intersect(q.w-q.z,w.w-w.z) { return None; }
        if let Some(planes)=&self.planes {
            for plane in planes {
                if !intersect(plane.dot(origin.extend(1.)),plane.dot(direction.extend(0.))) { return None; }
            }
        }
        Some((origin+start*direction,direction,end-start))
    }
}

pub(in super::super) struct Projection {
    pub matrix: Mat4,
    pub normal: Vec3,
    viewport: Viewport,
}

impl Projection {
    pub(in super::super) fn read(e: &NativeEngine, t: &Targets) -> Rna<Self> {
        let viewport=Viewport::from_context(e,t)?;
        Ok(Self {matrix:viewport.perspective,normal:viewport.inverse_view.z_axis.truncate().normalize(),viewport})
    }

    pub(super) fn view_vector(&self, vec: Vec2) -> Vec3 {
        self.viewport.inverse_view.transform_vector3(vec.extend(0.))
    }

    pub(super) fn orientation(&self) -> [[f32; 3]; 3] {
        [self.viewport.inverse_view.x_axis.truncate(),self.viewport.inverse_view.y_axis.truncate(),self.normal]
            .map(|v| v.normalize().to_array())
    }

    pub(in super::super) fn screen(&self, p: Vec3) -> Vec2 {
        self.viewport.project(p).unwrap_or(Vec2::NAN)
    }

    pub(in super::super) fn ray(&self, xy: Vec2) -> (Vec3, Vec3) {
        let near=self.viewport.unproject(xy,-1.);
        if self.viewport.is_perspective {
            let eye=self.viewport.inverse_view.w_axis.truncate();
            (eye,(near-eye).normalize())
        } else {(near,-self.normal)}
    }

    pub(in super::super) fn at_depth(&self, xy: Vec2, depth: Vec3) -> Vec3 {
        self.viewport.world_at(xy,depth)
    }
}

pub(super) fn cursor(e: &NativeEngine, t: &Targets) -> Rna<Vec3> {
    let scene = t.scene(e)?;
    Ok(Vec3::from_array(e.value(scene)?.floats::<3>("cursor.location")))
}


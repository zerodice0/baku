use super::camera::Camera;
use crate::{client::OpContext, editor::Cx};
use ba_ui_rpc::bku2::viewport::Placement;
use egui::{Align2, Color32, FontId, Modifiers, Painter, PointerButton, Pos2, Stroke, Ui, pos2, vec2};
use glam::{Vec2, Vec3};
use serde_json::json;

pub(super) const OP: &str = "view3d.interactive_add";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape { Cube, Cylinder, Cone, UvSphere, IcoSphere, QuadSphere }

impl Shape {
    pub const ALL: [Self; 6] = [Self::Cube, Self::Cylinder, Self::Cone, Self::UvSphere, Self::IcoSphere, Self::QuadSphere];

    pub fn label(self) -> &'static str {
        match self {
            Self::Cube => "Add Cube", Self::Cylinder => "Add Cylinder", Self::Cone => "Add Cone",
            Self::UvSphere => "Add UV Sphere", Self::IcoSphere => "Add Icosphere", Self::QuadSphere => "Add Quad Sphere",
        }
    }

    fn operator_value(self) -> &'static str {
        match self {
            Self::Cube => "CUBE", Self::Cylinder => "CYLINDER", Self::Cone => "CONE",
            Self::UvSphere => "SPHERE_UV", Self::IcoSphere => "SPHERE_ICO", Self::QuadSphere => "SPHERE_QUAD",
        }
    }
}

#[derive(Default, PartialEq, Eq)]
enum Stage { #[default] Idle, Base, Depth, Closing }

#[derive(Default)]
pub(super) struct Input {
    stage:Stage,
    attached:bool,
    shape:Option<Shape>,
}

impl Input {
    pub fn active(&self) -> bool { self.stage != Stage::Idle }

    pub fn update(&mut self, ui: &Ui, cx: &mut Cx<'_>, painter: &Painter, camera: Camera,
        selected: Option<Shape>, modal: bool, state: Option<Placement>, pointer: Option<Pos2>,
        captured: Option<Pos2>, modifiers: Modifiers, enter: bool, cancel: bool,
    ) -> bool {
        if self.attached && !modal { *self=Self::default(); }
        self.attached=modal;
        if self.stage == Stage::Closing { return true; }
        if self.stage == Stage::Idle {
            match state.map(|p| p.stage) {
                Some(1) => self.stage = Stage::Base,
                Some(2) => self.stage = Stage::Depth,
                _ if !modal && selected.is_none() => return false,
                _ => {}
            }
        }
        let (press, release) = ui.input(|input| (
            input.pointer.button_pressed(PointerButton::Primary),
            input.pointer.button_released(PointerButton::Primary),
        ));
        let at = captured.unwrap_or(camera.rect.center());
        let send = |cx: &mut Cx<'_>, phase, value, at: Pos2, shape: Option<Shape>| {
            let [x, y] = camera.region(at);
            let event = json!({"phase":phase,"type":"LEFTMOUSE","value":value,
                "mouse_region_x":x,"mouse_region_y":y,"center_toggle":modifiers.alt,"aspect_toggle":modifiers.shift});
            let args = shape.map_or_else(||json!({}), |shape|json!({"primitive_type":shape.operator_value()}));
            cx.client.op_in(OP,args,OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",
                members:json!({"event":event,"viewport":camera.context()})});
        };
        if (cancel || self.shape.is_some_and(|opening|selected!=Some(opening))) && (modal || self.active()) {
            send(cx,"CANCEL","NOTHING",at,None);
            self.stage = if modal {Stage::Closing} else {Stage::Idle};
            self.shape=None;
            return true;
        }
        if self.stage == Stage::Idle && let Some(point) = pointer && (press || enter) {
            send(cx,"BEGIN","PRESS",point,selected);
            self.stage=Stage::Base;
            self.shape=selected;
        }
        if self.stage == Stage::Base && (release || enter && !press && state.is_some()) {
            send(cx,"UPDATE","RELEASE",at,None);
            self.stage=Stage::Depth;
        } else if self.stage == Stage::Depth && state.is_some_and(|p|p.stage==2) && (press && pointer.is_some() || enter) {
            send(cx,"UPDATE","PRESS",at,None);
            self.stage=Stage::Closing;
            return true;
        }
        if let Some(state) = state { paint(state,camera,at,modifiers,painter); }
        let hint = match self.stage {
            Stage::Idle => "Drag to define the base",
            Stage::Base => "Release to set the base · Shift: fixed aspect · Alt: center",
            _ => "Click to set depth · Enter: confirm · Esc: cancel",
        };
        painter.text(camera.rect.center_bottom()-vec2(0.0,12.0),Align2::CENTER_BOTTOM,
            hint,FontId::proportional(13.0),Color32::WHITE);
        modal || self.active()
    }
}

fn paint(placement: Placement, camera: Camera, at: Pos2, modifiers: Modifiers, painter: &Painter) {
    let [u,v]=camera.region(at);
    let at=pos2(camera.rect.left()+u as f32,camera.rect.bottom()-v as f32);
    let [x,y,z]=placement.axes.map(Vec3::from_array);
    let origin=Vec3::from_array(placement.origin);
    let start=camera.unproject(at,0.0);
    let direction=(camera.unproject(at,1.0)-start).normalize_or_zero();
    let intersect=|anchor:Vec3,normal:Vec3| {
        let denominator=direction.dot(normal);
        if denominator.abs()<1e-5 {return None;}
        let hit=start+direction*((anchor-start).dot(normal)/denominator);
        hit.is_finite().then_some(hit)
    };
    let mut centered=placement.centered;
    let mut fixed=placement.fixed;
    let stage=(placement.stage-1) as usize;
    centered[stage]^=modifiers.alt;
    fixed[stage]^=modifiers.shift;
    let mut base=Vec2::from_array(placement.base);
    let mut depth=0.0;
    if stage==0 {
        let target=intersect(origin,z).unwrap_or_else(||camera.at_depth(at,origin));
        let delta=target-origin;
        base=Vec2::new(x.dot(delta),y.dot(delta));
    } else {
        let anchor=origin+x*base.x+y*base.y;
        let eye=camera.view.inverse().z_axis.truncate();
        let normal=(eye-z*z.dot(eye)).normalize_or_zero();
        depth=intersect(anchor,normal).map_or_else(|| {
            let [u,v]=placement.initial_pixel;
            let initial=pos2(camera.rect.left()+u,camera.rect.bottom()-v);
            let scale=camera.at_depth(initial,anchor).distance(camera.at_depth(initial-vec2(0.0,1.0),anchor));
            (initial.y-at.y)*scale
        }, |point|z.dot(point-anchor));
    }
    if fixed[0] {base=Vec2::splat(base.abs().max_element()).copysign(base);}
    let width=base.abs()*if centered[0] {2.0} else {1.0};
    if fixed[1] && depth!=0.0 {depth=width.max_element().copysign(depth);}
    let mut center=origin;
    if !centered[0] {center+=(x*base.x+y*base.y)*0.5;}
    if !centered[1] {center+=z*depth*0.5;}
    let height=depth.abs()*if centered[1]&&!fixed[1] {2.0} else {1.0};
    let points:[Option<Pos2>;8]=std::array::from_fn(|i| {
        let sign=|axis|if i&(1usize<<axis)==0usize {-0.5} else {0.5};
        camera.project(center+x*(width.x*sign(0))+y*(width.y*sign(1))+z*(height*sign(2)))
    });
    let pen=Stroke::new(1.5,Color32::from_rgb(255,151,78));
    for (a,b) in [(0,1),(1,3),(3,2),(2,0),(4,5),(5,7),(7,6),(6,4),(0,4),(1,5),(2,6),(3,7)]
        .into_iter().take(if stage==0 {4} else {12}) {
        if let (Some(a),Some(b))=(points[a],points[b]) {painter.line_segment([a,b],pen);}
    }
}

use super::{camera::Camera, edit_preview::{Cage,Draft}, placement::Shape, transport::{Detail, Scene}};
use std::sync::Arc;
use crate::{client::OpContext, editor::Cx};
use egui::{Color32, Modifiers, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2};
use glam::{Mat3, Mat4, Quat, Vec3};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Tool {
    #[default] Select,
    Box, Circle, Lasso, Cursor, Measure, Move, Rotate, Scale, Transform, Extrude, Bevel, Inset, Loop, Knife, EdgeSlide, VertexSlide, Brush, Add(Shape),
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self { Self::Select=>"Select", Self::Box=>"Box Select", Self::Circle=>"Circle Select", Self::Lasso=>"Lasso Select",
            Self::Cursor=>"3D Cursor", Self::Measure=>"Measure",Self::Move=>"Move", Self::Rotate=>"Rotate", Self::Scale=>"Scale", Self::Transform=>"Transform",
            Self::Extrude=>"Extrude", Self::Bevel=>"Bevel", Self::Inset=>"Inset", Self::Loop=>"Loop Cut", Self::Knife=>"Knife", Self::Brush=>"Brush",
            Self::EdgeSlide=>"Edge Slide",Self::VertexSlide=>"Vertex Slide",Self::Add(shape)=>shape.label() }
    }

    /// Cell in the upstream geometry icon atlas, in reading order.
    pub fn icon(self) -> usize {
        match self {
            Self::Select=>0, Self::Box=>1, Self::Circle=>2, Self::Lasso=>3, Self::Cursor=>4,
            Self::Move=>5, Self::Rotate=>6, Self::Scale=>7, Self::Transform=>8, Self::Measure=>9,
            Self::Extrude=>10, Self::Inset=>11, Self::Bevel=>12, Self::Loop=>13, Self::Knife=>14,
            Self::EdgeSlide=>15, Self::VertexSlide=>16, Self::Brush=>17,
            Self::Add(Shape::Cube)=>18, Self::Add(Shape::Cylinder)=>19, Self::Add(Shape::Cone)=>20,
            Self::Add(Shape::UvSphere|Shape::IcoSphere|Shape::QuadSphere)=>21,
        }
    }

    pub fn transform(self) -> bool { matches!(self, Self::Move | Self::Rotate | Self::Scale | Self::Transform | Self::Extrude) }

    pub fn keymap(self)->Option<&'static str> {
        Some(match self {
            Self::Select=>"3D View Tool: Tweak",
            Self::Box=>"3D View Tool: Select Box",
            Self::Circle=>"3D View Tool: Select Circle",
            Self::Lasso=>"3D View Tool: Select Lasso",
            Self::Cursor=>"3D View Tool: Cursor",
            Self::Measure=>"3D View Tool: Measure",
            Self::Move=>"3D View Tool: Move",
            Self::Rotate=>"3D View Tool: Rotate",
            Self::Scale=>"3D View Tool: Scale",
            Self::Transform=>"3D View Tool: Transform",
            Self::Extrude=>"3D View Tool: Edit Mesh, Extrude Region",
            Self::Bevel=>"3D View Tool: Edit Mesh, Bevel",
            Self::Inset=>"3D View Tool: Edit Mesh, Inset Faces",
            Self::Loop=>"3D View Tool: Edit Mesh, Loop Cut",
            Self::Knife=>"3D View Tool: Edit Mesh, Knife",
            Self::Add(_)=>"3D View Tool: Object, Add Primitive",
            Self::EdgeSlide=>"3D View Tool: Edit Mesh, Edge Slide",
            Self::VertexSlide=>"3D View Tool: Edit Mesh, Vertex Slide",
            Self::Brush=>return None,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Gizmo {
    pub operation: Tool,
    pub axis: Option<usize>,
}

#[derive(Clone,Copy)]
pub(super) struct KnifePoint {
    pub pos:Pos2,
    pub midpoint:bool,
    pub bypass:bool,
}

impl KnifePoint {
    pub fn new(pos:Pos2,modifiers:Modifiers)->Self {
        Self {pos,midpoint:modifiers.shift,bypass:modifiers.ctrl}
    }
}

#[derive(Default)]
pub(super) struct KnifeInput {
    pub paths:Vec<Vec<KnifePoint>>,
    pub angle:u8,
}

impl KnifeInput {
    pub fn current(&self)->Option<&[KnifePoint]> {self.paths.last().map(Vec::as_slice)}

    pub fn push(&mut self,point:KnifePoint)->bool {
        if self.paths.is_empty() {self.paths.push(Vec::new());}
        let path=self.paths.last_mut().unwrap();
        if path.last().is_some_and(|p|p.pos.distance_sq(point.pos)<1.0) {return false;}
        path.push(point);
        true
    }

    pub fn end(&mut self,closed:bool)->bool {
        let Some(path)=self.paths.last_mut() else {return false;};
        if path.is_empty() {return false;}
        if closed && path.len()>2 && path.last().unwrap().pos != path[0].pos {
            path.push(path[0]);
        }
        self.paths.push(Vec::new());
        true
    }

    pub fn undo(&mut self)->bool {
        if self.paths.last().is_some_and(Vec::is_empty) {self.paths.pop();}
        self.paths.last_mut().and_then(Vec::pop).is_some()
    }

    fn event_path(&self,camera:Camera)->Vec<Value> {
        self.paths.iter().filter(|path|path.len()>1).flat_map(|path|path.iter().enumerate().map(move |(i,p)| {
            let [x,y]=camera.region(p.pos);
            json!({"x":x,"y":y,"start":i==0,"shift":p.midpoint,"ctrl":p.bypass})
        })).collect()
    }
}

pub(super) struct Gesture {
    pub tool: Tool,
    pub axis: Option<usize>,
    pub start: Pos2,
    pub end: Pos2,
    pub pivot: Vec3,
    pub frame: Mat3,
    pub modifiers: Modifiers,
    pub radius: f32,
    pub path: Vec<(Pos2, f64, f32)>,
    pub knife: KnifeInput,
    pub started: f64,
    pub snap: bool,
    pub snap_element: &'static str,
    pub xray: bool,
    pub cage: Option<Cage>,
    pub draft: Option<Arc<Draft>>,
}

struct Transform {
    matrix: Mat4,
    value: Value,
    orient_axis: usize,
}

const AXES: [Vec3; 3] = [Vec3::X, Vec3::Y, Vec3::Z];
pub(super) const AXIS_COLORS: [Color32; 3] = [Color32::from_rgb(227, 72, 90), Color32::from_rgb(117, 185, 64), Color32::from_rgb(66, 141, 248)];
const ACCENT: Color32 = Color32::from_rgb(255, 151, 78);

impl Gesture {
    pub fn sample(&mut self, pos: Pos2, clock: f64, pressure: f32)->bool {
        let moved=self.end!=pos;
        self.end = pos;
        if matches!(self.tool, Tool::Circle | Tool::Lasso | Tool::Brush)
            && self.path.last().is_none_or(|(p, _, old)| p.distance_sq(pos) >= 1.0 || (pressure-old).abs() > 0.01) {
            self.path.push((pos, (clock - self.started).max(0.0), pressure));
            return true;
        }
        moved
    }

    fn transform(&self, camera: Camera) -> Transform {
        let delta = camera.at_depth(self.end, self.pivot) - camera.at_depth(self.start, self.pivot);
        let axes = [self.frame.x_axis, self.frame.y_axis, self.frame.z_axis];
        let project = |v: Vec3| self.frame.transpose() * v;
        let increment = self.snap && self.snap_element == "INCREMENT";
        let snap = |value: f32, grid: f32| if increment { (value / grid).round() * grid } else { value };
        let mut orient_axis = self.axis.unwrap_or(2);
        let (matrix, value) = match self.tool {
            Tool::Rotate => {
                let center = camera.project(self.pivot).unwrap_or(self.start);
                let a = self.start - center;
                let b = self.end - center;
                let facing = if self.axis.is_some() && axes[orient_axis].dot(camera.eye - self.pivot) < 0.0 { -1.0 } else { 1.0 };
                let angle = snap(-facing * (a.x * b.y - a.y * b.x).atan2(a.dot(b)), 5.0_f32.to_radians());
                if self.axis.is_none() {
                    let view_axis = camera.view.inverse().z_axis.truncate();
                    orient_axis = axes.iter().enumerate().max_by(|(_, a), (_, b)| a.dot(view_axis).abs().total_cmp(&b.dot(view_axis).abs())).map_or(2, |(i, _)| i);
                }
                (Mat4::from_quat(Quat::from_axis_angle(axes[orient_axis], angle)), json!(angle))
            }
            Tool::Scale => {
                let center = camera.project(self.pivot).unwrap_or(self.start);
                let base = self.start.distance(center);
                let scale = if base > 3.0 { self.end.distance(center) / base } else { ((self.end.x - self.start.x) * 0.01).exp() };
                let scale = snap(scale, 0.1).max(0.0001);
                let v = self.axis.map_or(Vec3::splat(scale), |a| Vec3::ONE + AXES[a] * (scale - 1.0));
                (Mat4::from_mat3(self.frame * Mat3::from_diagonal(v) * self.frame.transpose()), json!(v.to_array()))
            }
            _ => {
                let v = project(delta);
                let v = self.axis.map_or(v, |a| AXES[a] * v[a]);
                let d = if increment { v.round() } else { v };
                (Mat4::from_translation(self.frame * d), json!(d.to_array()))
            }
        };
        Transform { matrix: Mat4::from_translation(self.pivot) * matrix * Mat4::from_translation(-self.pivot), value, orient_axis }
    }

    pub fn preview(&self, camera: Camera) -> Mat4 {
        if self.tool.transform() { self.transform(camera).matrix } else { Mat4::IDENTITY }
    }

    pub fn distance(&self,camera:Camera)->f32 {
        camera.at_depth(self.start,self.pivot).distance(camera.at_depth(self.end,self.pivot))
    }

    pub fn update_draft(&mut self,camera:Camera,scene:&Scene) {
        self.draft=if self.tool==Tool::Knife {super::edit_preview::knife_draft(scene,self,camera).map(Arc::new)}
            else {self.cage.as_ref().and_then(|cage|cage.preview(self,camera)).map(|patch|Arc::new(vec![patch]))};
    }

    pub fn paint(&self, painter: &Painter, camera: Camera) {
        let pen = Stroke::new(1.5, ACCENT);
        match self.tool {
            Tool::Box => {
                let rect = Rect::from_two_pos(self.start, self.end);
                painter.rect_filled(rect, 0.0, ACCENT.gamma_multiply(0.12));
                painter.rect_stroke(rect, 0.0, pen, StrokeKind::Inside);
            }
            Tool::Circle => {
                let fill=Stroke::new(self.radius*2.0,ACCENT.gamma_multiply(0.18));
                if self.path.len()>1 {
                    painter.line(self.path.iter().map(|(p,_,_)|*p).collect(),fill);
                }
                painter.circle_stroke(self.end,self.radius,pen);
            }
            Tool::Lasso if self.path.len()>1 => {
                painter.line(self.path.iter().map(|(p, _, _)| *p).chain([self.start]).collect(),pen);
            }
            Tool::Knife => {
                for path in &self.knife.paths {
                    for line in path.windows(2) {painter.line_segment([line[0].pos,line[1].pos],pen);}
                }
                if let Some(last)=self.knife.current().and_then(|path|path.last()) {
                    painter.line_segment([last.pos,self.end],pen);
                }
                painter.circle_filled(self.end,3.0,ACCENT);
            }
            tool if tool.transform() => {
                if let Some(origin) = camera.project(self.pivot) {
                    let moved = self.preview(camera).transform_point3(self.pivot);
                    if let Some(end) = camera.project(moved) { painter.line_segment([origin, end], pen); }
                }
            }
            _ => {}
        }
    }

    fn pointer_path(&self,camera:Camera)->Value {
        Value::Array(self.path.iter().map(|(p,time,pressure)| {
            let [x,y]=camera.region(*p);
            json!({"x":x,"y":y,"time":time,"pressure":pressure})
        }).collect())
    }

    pub fn commit(&self,camera:Camera,cx:&mut Cx<'_>,active:Option<&Detail>) {
        self.commit_picked(camera,cx,active,None);
    }

    pub fn commit_picked(&self, camera: Camera, cx: &mut Cx<'_>, active: Option<&Detail>,picked:Option<Option<&str>>) {
        if self.tool==Tool::Box {
            commit_box(camera,cx,self.start,self.end,self.modifiers,self.xray);
            return;
        }
        let [x, y] = camera.region(self.end);
        let [x0, y0] = camera.region(self.start);
        let mode = if self.modifiers.ctrl { "SUB" } else if self.modifiers.shift { "ADD" } else { "SET" };
        let mut event = json!({"mouse_region_x":x0,"mouse_region_y":y0,"end_mouse_region_x":x,"end_mouse_region_y":y,
            "shift":self.modifiers.shift,"ctrl":self.modifiers.ctrl,"alt":self.modifiers.alt});
        let mut exec = "EXEC_DEFAULT";
        let (operator, args) = match self.tool {
            Tool::Select => ("view3d.select", json!({"location":[x,y],"toggle":self.modifiers.shift,"center":self.modifiers.ctrl,
                "object":self.modifiers.ctrl&&!self.modifiers.shift&&!self.modifiers.alt,"enumerate":self.modifiers.alt,
                "deselect_all":!self.modifiers.shift&&!self.modifiers.ctrl&&!self.modifiers.alt})),
            Tool::Circle => {
                event["path"]=self.pointer_path(camera);
                ("view3d.select_circle",json!({"x":x,"y":y,"radius":self.radius.round() as i32,"mode":mode}))
            }
            Tool::Lasso => ("view3d.select_lasso", json!({"path":self.path.iter().map(|(p,_,_)|json!({"loc":camera.region(*p)})).collect::<Vec<_>>(),"mode":mode})),
            Tool::Cursor => { exec = "INVOKE_DEFAULT"; ("view3d.cursor3d", json!({"use_depth":true,"orientation":"VIEW"})) }
            Tool::Knife => {
                let path=self.knife.event_path(camera);
                if path.len()<2 {return;}
                exec = "INVOKE_DEFAULT";
                event["path"]=json!(path);
                ("mesh.knife_tool", json!({"wait_for_input":false,"use_occlude_geometry":!self.xray,
                    "angle_snapping":(["NONE","SCREEN","RELATIVE"][self.knife.angle as usize])}))
            }
            Tool::Loop => {
                exec="INVOKE_DEFAULT";
                let slide=self.cage.as_ref().map_or(0.0,|cage|cage.slide(self));
                ("mesh.loopcut_slide",json!({"MESH_OT_loopcut":{"number_cuts":1},"TRANSFORM_OT_edge_slide":{"value":slide}}))
            }
            Tool::Bevel | Tool::Inset => {
                let offset=self.distance(camera);
                if offset==0.0 {return;}
                if self.tool==Tool::Inset {("mesh.inset",json!({"thickness":offset}))}
                else {("mesh.bevel",json!({"offset":offset,"segments":1,"affect":"EDGES"}))}
            }
            Tool::Brush => {
                let Some(active)=active else {return;};
                let Some(operator)=brush_operator(active.object.mode) else {return;};
                exec = "INVOKE_DEFAULT";
                let mut args=json!({"mode":if self.modifiers.ctrl {"INVERT"} else {"NORMAL"}});
                if matches!(active.object.mode,2|4|16|4096) {
                    // Let these brushes perform their native spacing, jitter and pressure mapping.
                    event["path"]=self.pointer_path(camera);
                } else {
                    args["stroke"]=Value::Array(self.path.iter().enumerate().map(|(i,(p,time,pressure))| {
                        let mouse=camera.region(*p);
                        json!({"mouse":mouse,"mouse_event":mouse,"time":time,"is_start":i==0,"pressure":pressure})
                    }).collect());
                    if active.object.mode==8 {args["override_location"]=json!(true);}
                }
                (operator,args)
            }
            tool if tool.transform() => {
                let change = self.transform(camera);
                if change.matrix == Mat4::IDENTITY { return; }
                let mut args = json!({"value":change.value,"orient_matrix":self.frame.to_cols_array_2d(),"orient_matrix_type":"GLOBAL",
                    "constraint_axis":std::array::from_fn::<_,3,_>(|i| self.axis == Some(i)),"snap":self.snap});
                if self.snap {args["snap_elements"]=json!([self.snap_element]);}
                let id = match tool {
                    Tool::Rotate => { args["orient_axis"] = json!(["X","Y","Z"][change.orient_axis]);args["center_override"] = json!(self.pivot.to_array());"transform.rotate" }
                    Tool::Scale => { args["center_override"] = json!(self.pivot.to_array()); "transform.resize" }
                    Tool::Extrude => {
                        args=json!({"TRANSFORM_OT_translate":{"value":change.matrix.w_axis.truncate().to_array()}});
                        "mesh.extrude_region_move"
                    }
                    _ => "transform.translate",
                };
                (id,args)
            }
            _ => return,
        };
        let mut viewport=camera.context();
        viewport["xray"]=json!(self.xray);
        let mut members=json!({"event":event,"viewport":viewport});
        if let Some(picked)=picked {
            members["viewport_pick_resolved"]=json!(true);
            if let Some(name)=picked {
                members["viewport_pick"]=json!({"$rna":format!("D.objects[{}]",json!(name))});
            }
        }
        cx.client.op_in(operator,args,OpContext {area:cx.area,region:"WINDOW",exec,members});
    }
}

pub(super) fn commit_box(camera:Camera,cx:&mut Cx<'_>,start:Pos2,end:Pos2,modifiers:egui::Modifiers,xray:bool) {
    let [x0,y0]=camera.region(start);
    let [x,y]=camera.region(end);
    let mode=if modifiers.ctrl {"SUB"} else if modifiers.shift {"ADD"} else {"SET"};
    let args=json!({"xmin":x.min(x0),"xmax":x.max(x0),"ymin":y.min(y0),"ymax":y.max(y0),"mode":mode});
    let mut viewport=camera.context();
    viewport["xray"]=json!(xray);
    let event=json!({"mouse_region_x":x0,"mouse_region_y":y0,"end_mouse_region_x":x,"end_mouse_region_y":y,
        "shift":modifiers.shift,"ctrl":modifiers.ctrl,"alt":modifiers.alt});
    cx.client.op_in("view3d.select_box",args,OpContext{area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members:json!({"viewport":viewport,"event":event})});
}

pub(super) fn brush_operator(mode: u32) -> Option<&'static str> {
    match mode {
        2 => Some("sculpt.brush_stroke"), 4 => Some("paint.vertex_paint"), 8 => Some("paint.weight_paint"), 16 => Some("paint.image_paint"),
        256 => Some("grease_pencil.brush_stroke"), 512 => Some("grease_pencil.sculpt_paint"), 1024 => Some("grease_pencil.weight_brush_stroke"),
        2048 => Some("grease_pencil.vertex_brush_stroke"), 4096 => Some("sculpt_curves.brush_stroke"), _ => None,
    }
}

pub(super) fn paint_rulers(painter:&Painter,camera:Camera,rulers:&[ba_ui_rpc::bku2::viewport::Ruler]) {
    use egui::{Align2,FontId};
    for ruler in rulers {
        let [a,b,c]=ruler.points.map(Vec3::from_array);
        let [Some(pa),Some(pc)]=[camera.project(a),camera.project(c)] else {continue;};
        let pen=Stroke::new(1.25,if ruler.active {ACCENT} else {Color32::WHITE});
        let (label,at)=if ruler.angle {
            let Some(pb)=camera.project(b) else {continue;};
            painter.line_segment([pa,pb],pen);
            painter.line_segment([pb,pc],pen);
            painter.circle_stroke(pb,4.0,pen);
            let u=(a-b).normalize_or_zero();
            let v=(c-b).normalize_or_zero();
            let angle=u.dot(v).clamp(-1.0,1.0).acos().to_degrees();
            (format!("{angle:.2}°"),pb)
        } else {
            painter.line_segment([pa,pc],pen);
            (format!("{:.4}",a.distance(c)),pa.lerp(pc,0.5))
        };
        painter.circle_stroke(pa,4.0,pen);
        painter.circle_stroke(pc,4.0,pen);
        painter.text(at-egui::vec2(0.0,6.0),Align2::CENTER_BOTTOM,label,FontId::monospace(13.0),pen.color);
    }
}

pub(super) fn ruler_hit(camera:Camera,rulers:&[ba_ui_rpc::bku2::viewport::Ruler],at:Pos2,
    insert_angle:bool)->Option<(usize,usize)> {
    let mut best=None;
    let mut limit=64.0;
    for (i,ruler) in rulers.iter().enumerate() {
        let p=ruler.points.map(|p|camera.project(Vec3::from_array(p)));
        for (j,point) in p.into_iter().enumerate() {
            if j==1&&!ruler.angle {continue;}
            if let Some(point)=point {
                let square=point.distance_sq(at);
                if square<limit {limit=square;best=Some((i,j));}
            }
        }
        if insert_angle && !ruler.angle && let [Some(a),_,Some(b)]=p {
            let d=b-a;
            let t=((at-a).dot(d)/d.length_sq().max(f32::EPSILON)).clamp(0.0,1.0);
            let square=(a+d*t).distance_sq(at);
            if square<limit {limit=square;best=Some((i,1));}
        }
    }
    best
}

pub(super) fn position(bytes: &[u8], index: usize) -> Option<Vec3> {
    let p = bytes.get(index.checked_mul(12)?..index.checked_add(1)?.checked_mul(12)?)?;
    Some(Vec3::from_array(std::array::from_fn(|i|f32::from_le_bytes(p[i*4..i*4+4].try_into().unwrap()))))
}

pub(super) fn nearest_edge(detail: &Detail, camera: Camera, point: Pos2) -> Option<usize> {
    let world = Mat4::from_cols_array(&detail.object.world);
    detail.columns[1].chunks_exact(8).enumerate().filter_map(|(i, pair)| {
        if detail.columns[5].get(i).is_some_and(|&f| f & 2 != 0) { return None; }
        let ids=pair.as_chunks::<4>().0.first_chunk::<2>()?.map(u32::from_le_bytes);
        let a=position(&detail.columns[0],ids[0] as usize)?;
        let b=position(&detail.columns[0],ids[1] as usize)?;
        let [a,b] = [camera.project(world.transform_point3(a))?,camera.project(world.transform_point3(b))?];
        let delta = b-a;
        let t=((point-a).dot(delta)/delta.length_sq().max(f32::EPSILON)).clamp(0.0,1.0);
        let squared=point.distance_sq(a+delta*t);
        (squared<50.0_f32.powi(2)).then_some((squared,i))
    }).min_by(|a,b|a.0.total_cmp(&b.0)).map(|(_,i)|i)
}

pub(super) fn pivot(scene: &Scene, active: Option<&Detail>, kind: &str) -> Option<Vec3> {
    if kind == "CURSOR" { return Some(scene.cursor); }
    let mut sum = Vec3::ZERO;
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let mut count = 0usize;
    let mut add = |v: Vec3| { sum += v; min = min.min(v); max = max.max(v); count += 1; };
    if let Some(detail) = active.filter(|a| a.object.mode & 1 != 0 && !a.columns[4].is_empty()) {
        let world = Mat4::from_cols_array(&detail.object.world);
        for (i,&flag) in detail.columns[4].iter().enumerate() {
            if flag == 1 { if let Some(p)=position(&detail.columns[0],i) { add(world.transform_point3(p)); } }
        }
    } else if kind == "ACTIVE_ELEMENT" {
        if let Some(active) = active { add(Mat4::from_cols_array(&active.object.world).w_axis.truncate()); }
    } else {
        for detail in &scene.details {
            if detail.object.flags & 3 == 3 { add(Mat4::from_cols_array(&detail.object.world).w_axis.truncate()); }
        }
    }
    if count == 0 { None } else if kind == "BOUNDING_BOX_CENTER" { Some((min+max)*0.5) } else { Some(sum/count as f32) }
}

pub(super) fn gizmo(painter: &Painter, camera: Camera, pivot: Vec3, frame: Mat3, tool: Tool, pointer: Option<Pos2>) -> Option<Gizmo> {
    let center = camera.project(pivot)?;
    let size = camera.at_depth(center + Vec2::new(68.0, 0.0), pivot).distance(pivot);
    let axes = [frame.x_axis, frame.y_axis, frame.z_axis];
    let mut hit = None;
    let mut best = 10.0;
    for (axis, (direction, color)) in axes.into_iter().zip(AXIS_COLORS).enumerate() {
        let Some(dot)=camera.project(pivot+direction*size) else {continue;};
        let d = dot-center;
        if tool != Tool::Rotate && d.length_sq() > 9.0 {
            let line_distance = |p: Pos2| p.distance(center + d * ((p-center).dot(d)/d.length_sq()).clamp(0.2,1.0));
            painter.line_segment([center + d * 0.2, dot], Stroke::new(2.0, color));
            let handles_scale = matches!(tool, Tool::Scale | Tool::Transform);
            if handles_scale { painter.rect_filled(Rect::from_center_size(dot, Vec2::splat(8.0)),0.0,color); }
            else { painter.circle_filled(dot,4.0,color); }
            if let Some(p) = pointer {
                let distance = line_distance(p);
                if distance < best {
                    best = distance;
                    hit = Some(Gizmo { operation: if tool == Tool::Transform { if p.distance(dot) < 9.0 { Tool::Scale } else { Tool::Move } } else { tool }, axis: Some(axis) });
                }
            }
        }
        if matches!(tool, Tool::Rotate | Tool::Transform) {
            let [u,v] = [axes[(axis+1)%3],axes[(axis+2)%3]];
            let radius = if tool == Tool::Transform { 1.25 } else { 0.9 } * size;
            let arc: Vec<_> = (0..=48).filter_map(|i| { let angle=i as f32 * std::f32::consts::TAU/48.0;
                camera.project(pivot + (u*angle.cos()+v*angle.sin())*radius) }).collect();
            if let Some(p)=pointer {
                for pair in arc.windows(2) {
                    let d = pair[1]-pair[0];
                    let distance = (pair[0]+d*((p-pair[0]).dot(d)/d.length_sq().max(0.001)).clamp(0.0,1.0)).distance(p);
                    if distance < best { best=distance;hit=Some(Gizmo { operation:Tool::Rotate,axis:Some(axis) }); }
                }
            }
            painter.line(arc, Stroke::new(1.4,color));
        }
    }
    painter.circle_stroke(center, 7.0, Stroke::new(1.0, Color32::WHITE));
    hit
}

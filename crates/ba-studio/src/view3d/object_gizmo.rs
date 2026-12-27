use super::{modal_members,modal_op};
use super::super::{camera::Camera,transport::Detail};
use crate::{client::{Client,OpContext},editor::Cx};
use egui::{Align2,Color32,FontId,Painter,Pos2,Stroke,Vec2};
use glam::{Mat4,Vec3};
use serde_json::json;

const OP:&str="gizmogroup.gizmo_tweak";

#[derive(Clone,Copy)]
struct Target {
    key:&'static str,
    label:&'static str,
    owner:&'static str,
    path:&'static str,
    axis:Vec3,
    min:f32,
    max:f32,
    factor:f32,
}

const TARGETS:[Target;9]=[
    Target {key:"LENS",label:"Focal Length",owner:".data",path:"lens",axis:Vec3::NEG_Z,min:1.0,max:f32::MAX,factor:1.},
    Target {key:"ORTHO",label:"Orthographic Scale",owner:".data",path:"ortho_scale",axis:Vec3::X,min:0.001,max:f32::MAX,factor:0.05},
    Target {key:"FOCUS",label:"Focus Distance",owner:".data.dof",path:"focus_distance",axis:Vec3::NEG_Z,min:0.,max:f32::MAX,factor:0.10},
    Target {key:"RADIUS",label:"Light Radius",owner:".data",path:"shadow_soft_size",axis:Vec3::X,min:0.,max:f32::MAX,factor:0.03},
    Target {key:"SPOT",label:"Spot Angle",owner:".data",path:"spot_size",axis:Vec3::NEG_Z,min:0.017_453_292,max:std::f32::consts::PI,factor:0.015},
    Target {key:"WIDTH",label:"Area Light Width",owner:".data",path:"size",axis:Vec3::X,min:0.,max:f32::MAX,factor:0.04},
    Target {key:"HEIGHT",label:"Area Light Height",owner:".data",path:"size_y",axis:Vec3::Y,min:0.,max:f32::MAX,factor:0.04},
    Target {key:"EMPTY",label:"Image Size",owner:"",path:"empty_display_size",axis:Vec3::X,min:0.0001,max:1000.,factor:0.04},
    Target {key:"WIND",label:"Wind Strength",owner:".field",path:"strength",axis:Vec3::Z,min:-f32::MAX,max:f32::MAX,factor:0.25},
];

pub(super) struct Drag {
    target:Target,
    start:Pos2,
    base:Pos2,
    handle:Pos2,
    axis:Vec2,
    initial:f32,
    value:f32,
    cursor:Pos2,
}

fn draw(painter:&Painter,base:Pos2,handle:Pos2,active:bool,label:&str) {
    let color=if active {Color32::WHITE}else{Color32::from_rgb(103,199,245)};
    painter.line_segment([base,handle],Stroke::new(1.5,color));
    painter.circle_filled(handle,4.5,color);
    if active {
        painter.text(handle+Vec2::new(8.,0.),Align2::LEFT_CENTER,label,FontId::proportional(12.),color);
    }
}

pub(super) fn begin(cx:&mut Cx<'_>,camera:Camera,painter:&Painter,active:&Detail,hover:Option<Pos2>,start:Option<Pos2>)->Option<Drag> {
    let object=&active.object;
    if object.mode!=0 {return None;}
    let matrix=Mat4::from_cols_array(&object.world);
    let origin=matrix.w_axis.truncate();
    let base=camera.project(origin)?;
    let key=format!("view3d.gizmo.{}.{}",cx.area,object.id);
    let (revision,rows)=cx.client.panel_query_versioned(&key,r#"
        const o=D.objects[params.name], d=o.data, rows=[];
        if (o.type === 'CAMERA') {
            if (d.type === 'PERSP') rows.push(['LENS',d.lens]);
            if (d.type === 'ORTHO') rows.push(['ORTHO',d.ortho_scale]);
            if (d.show_limits && !d.dof.focus_object) rows.push(['FOCUS',d.dof.focus_distance]);
        } else if (o.type === 'LIGHT') {
            if (d.type === 'POINT' || d.type === 'SPOT') rows.push(['RADIUS',d.shadow_soft_size]);
            if (d.type === 'SPOT') rows.push(['SPOT',d.spot_size]);
            if (d.type === 'AREA') {
                rows.push(['WIDTH',d.size]);
                if (d.shape === 'RECTANGLE' || d.shape === 'ELLIPSE') rows.push(['HEIGHT',d.size_y]);
            }
        } else if (o.empty_display_type === 'IMAGE' && d) rows.push(['EMPTY',o.empty_display_size]);
        if (o.field && o.field.type === 'WIND') rows.push(['WIND',o.field.strength]);
        return rows;
    "#,json!({"name":object.name}),crate::client::PanelReadScope::SelectionInvariant)?;
    let rows=rows.as_ref().ok()?.as_array()?;
    let mut picked=None::<(Drag,f32)>;
    for (ordinal,row) in rows.iter().enumerate() {
        let Some((key,value))=row[0].as_str().zip(row[1].as_f64()) else {continue;};
        let Some(&target)=TARGETS.iter().find(|target|target.key==key) else {continue;};
        let value=value as f32;
        if !value.is_finite() {continue;}
        let direction=matrix.transform_vector3(target.axis).normalize_or_zero();
        let projected=camera.project(origin+direction).map_or(Vec2::ZERO,|p|p-base);
        let axis=if projected.length()>0.01 {projected.normalized()}else{Vec2::new(0.,-1.)};
        let handle=base+axis*(53.0+ordinal as f32*17.0);
        let hovered=hover.is_some_and(|point|point.distance_sq(handle)<=81.0);
        draw(painter,base,handle,hovered,target.label);
        if let Some(start)=start {
            let distance=start.distance_sq(handle);
            if distance<=81.0&&picked.as_ref().is_none_or(|(_,d)|distance<*d) {
                picked=Some((Drag {target,start,base,handle,axis,initial:value,value,cursor:start},distance));
            }
        }
    }
    let (drag,_)=picked?;
    if revision!=cx.client.revision() {return None;}
    let target=drag.target;
    let owner=format!("D.objects[{}]{}",json!(object.name),target.owner);
    let mut members=modal_members(camera,drag.start,"BEGIN",json!({"gizmo":target.key,"property":target.path}));
    members["gizmo_pointer"]=Client::rna_path(&owner);
    cx.client.op_in(OP,json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",members});
    Some(drag)
}

impl Drag {
    /// Only the handle is updated during a drag. The native RNA write belongs to CONFIRM.
    pub(super) fn step(&mut self,cx:&mut Cx<'_>,camera:Camera,painter:&Painter,point:Option<Pos2>,
        confirm:bool,cancel:bool,precise:bool)->bool {
        if let Some(point)=point {self.cursor=point;}
        let point=self.cursor;
        let delta=(point-self.start).dot(self.axis);
        self.value=(self.initial+delta*self.target.factor*if precise {0.1}else{1.0}).clamp(self.target.min,self.target.max);
        if cancel || confirm {
            let edited=!cancel&&self.value!=self.initial;
            modal_op(cx,OP,camera,point,if edited {"CONFIRM"} else {"CANCEL"},if edited {json!({"value":self.value})} else {json!({})});
            return true;
        }
        let label=format!("{}: {:.3}",self.target.label,self.value);
        draw(painter,self.base,self.handle+self.axis*delta,true,&label);
        false
    }
}

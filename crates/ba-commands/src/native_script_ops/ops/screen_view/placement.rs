use super::*;
use super::modal::{event,phase,vector};
use super::super::{data_blocks::operator_bool,mesh_topology::primitive,viewport::Viewport};
use ba_core::dom::screen_session::{ScreenModal,ScreenModalData as Data,ScreenPlacement};
use glam::{EulerRot, Mat3, Quat, Vec3};

const ID:&str="view3d.interactive_add";
const SHAPES:[(&str,&str);6]=[
    ("CUBE","mesh.primitive_cube_add"),("CYLINDER","mesh.primitive_cylinder_add"),("CONE","mesh.primitive_cone_add"),
    ("SPHERE_UV","mesh.primitive_uv_sphere_add"),("SPHERE_ICO","mesh.primitive_ico_sphere_add"),("SPHERE_QUAD","mesh.primitive_quad_sphere_add"),
];

pub(super) fn poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).and_then(|h|e.value(h).ok()).is_none_or(|o|{
        let mode=o.int("mode");
        mode==0 || o.int("type")==1&&(mode==1 || mode==2&&o.ptr("sculpt_session.bm")==0
            &&!o.list("modifiers").any(|m|m.ty()=="MultiresModifierData"&&m.int("sculptlvl")>0))
    })
}

fn on_plane(view:&Viewport,pixel:Vec2,origin:Vec3,normal:Vec3)->Option<Vec3> {
    let a=view.unproject(pixel,-1.);
    let b=view.unproject(pixel,1.);
    let direction=(b-a).normalize_or_zero();
    let d=direction.dot(normal);
    if d.abs()<1e-5 {return None;}
    let hit=a+direction*((origin-a).dot(normal)/d);
    hit.is_finite().then_some(hit)
}

fn begin(e:&NativeEngine,t:&Targets,view:&Viewport,ev:&Value,pixel:Vec2,out:&mut ScreenPlacement)->Rna<()> {
    let scene=t.scene(e)?;
    let scene_value=e.value(scene)?;
    let cursor=Vec3::from_array(scene_value.floats("cursor.location"));
    let tools=scene_value.follow("toolsettings");
    let axis=tools.map_or(2,|s|s.int("plane_axis").clamp(0,2) as usize);
    let basis=[Vec3::X,Vec3::Y,Vec3::Z];
    let mut z=vector(ev,"plane_normal").map(Vec3::from_array).unwrap_or(basis[axis]).normalize_or_zero();
    if z==Vec3::ZERO {z=basis[axis];}
    let seed=vector(ev,"plane_x").map(Vec3::from_array).unwrap_or(basis[(axis+1)%3]);
    let mut x=(seed-z*z.dot(seed)).normalize_or_zero();
    if x==Vec3::ZERO {x=z.any_orthonormal_vector();}
    let origin=if let Some(point)=vector(ev,"snap_position") {Vec3::from_array(point)}else{
        super::selection::ray(e,t,view,pixel)?.map(|hit|Vec3::from_array(hit.position))
            .or_else(||on_plane(view,pixel,cursor,z)).unwrap_or_else(||view.world_at(pixel,cursor))
    };
    out.origin=origin.to_array();
    out.center=out.origin;
    out.axes=[x.to_array(),z.cross(x).to_array(),z.to_array()];
    out.stage=1;
    Ok(())
}

fn bounds(p:&mut ScreenPlacement,centered:[bool;2],fixed:[bool;2]) {
    let [x,y,z]=p.axes.map(Vec3::from_array);
    let mut base=Vec2::from_array(p.base);
    if fixed[0] {
        let extent=base.abs().max_element();
        base=Vec2::new(extent.copysign(base.x),extent.copysign(base.y));
    }
    let width=if centered[0] {base.abs()*2.}else{base.abs()};
    let mut depth=p.depth;
    if fixed[1]&&depth!=0. {depth=width.max_element().copysign(depth);}
    let mut center=Vec3::from_array(p.origin);
    if !centered[0] {center+=(x*base.x+y*base.y)*0.5;}
    if !centered[1] {center+=z*depth*0.5;}
    let height=if centered[1]&&!fixed[1] {depth.abs()*2.}else{depth.abs()};
    p.center=center.to_array();
    p.half_extent=[width.x*0.5,width.y*0.5,height*0.5];
}

pub(super) fn place(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t) else {return Ok(CANCELLED);};
    let Some(region)=t.region else {return Ok(CANCELLED);};
    let pixel=event_point(t,false).or_else(||e.screen_modal(region).map(|s|Vec2::from_array(s.pixel))).unwrap_or_default();
    let mut state=if let Some(state)=e.screen_modal(region).filter(|s|s.operator==ID).cloned(){state}else{
        if e.screen_modal(region).is_some()||phase(t)!="BEGIN" {return Ok(CANCELLED);}
        let fallback=t.member_value("active_tool").and_then(Value::as_str).and_then(|tool|match tool.rsplit('.').next()? {
            "add_cube"=>Some("CUBE"),"add_cylinder"=>Some("CYLINDER"),"add_cone"=>Some("CONE"),
            "add_uv_sphere"=>Some("SPHERE_UV"),"add_ico_sphere"=>Some("SPHERE_ICO"),"add_quad_sphere"=>Some("SPHERE_QUAD"),_=>None,
        }).unwrap_or("CUBE");
        let kind=choice(k,"primitive_type",fallback,&SHAPES.map(|(name,_)|name))?;
        let primitive=SHAPES.iter().position(|(n,_)|*n==kind).expect("known shape") as u8;
        let centered=[choice(k,"plane_origin_base","EDGE",&["EDGE","CENTER"])?=="CENTER",
            choice(k,"plane_origin_depth","EDGE",&["EDGE","CENTER"])?=="CENTER"];
        let fixed=[choice(k,"plane_aspect_base","FREE",&["FREE","FIXED"])?=="FIXED",
            choice(k,"plane_aspect_depth","FREE",&["FREE","FIXED"])?=="FIXED"];
        ScreenModal {operator:ID,initial_pixel:pixel.to_array(),pixel:pixel.to_array(),data:Data::Placement(ScreenPlacement {
            primitive,stage:0,origin:[0.;3],axes:[[0.;3];3],base:[0.;2],depth:0.,centered,fixed,center:[0.;3],half_extent:[0.;3],
        })}
    };
    if phase(t)=="CANCEL" {e.screen_set_modal(region,None);return Ok(CANCELLED);}
    let Data::Placement(p)=&mut state.data else {return Ok(CANCELLED);};
    let kind=event.get("type").and_then(Value::as_str);
    let value=event.get("value").and_then(Value::as_str);
    let pressed=kind==Some("LEFTMOUSE")&&value==Some("PRESS");
    let released=kind==Some("LEFTMOUSE")&&value==Some("RELEASE");
    let key=|k|event.get(k).and_then(Value::as_bool)==Some(true);
    let view=Viewport::from_context(e,t)?;
    if p.stage==0 {
        if pressed || phase(t)=="BEGIN"&&!operator_bool(k,"wait_for_input",true)? {
            begin(e,t,&view,event,pixel,p)?;
            state.initial_pixel=pixel.to_array();
        }
    }else{
        let [x,y,z]=p.axes.map(Vec3::from_array);
        let origin=Vec3::from_array(p.origin);
        let snap=vector(event,"snap_position").map(Vec3::from_array);
        let mut centered=p.centered;
        let mut fixed=p.fixed;
        centered[(p.stage-1) as usize]^=key("center_toggle");
        fixed[(p.stage-1) as usize]^=key("aspect_toggle");
        if p.stage==1 {
            let target=snap.or_else(||on_plane(&view,pixel,origin,z)).unwrap_or_else(||view.world_at(pixel,origin));
            let delta=target-origin;
            p.base=[x.dot(delta),y.dot(delta)];
            if released||phase(t)=="CONFIRM" {
                p.stage=2;
                state.initial_pixel=pixel.to_array();
                p.centered[1]^=key("center_toggle");
                p.fixed[1]^=key("aspect_toggle");
            }
            bounds(p,centered,fixed);
        }else{
            let anchor=origin+x*p.base[0]+y*p.base[1];
            let eye=view.inverse_view.z_axis.truncate();
            let normal=(eye-z*z.dot(eye)).normalize_or_zero();
            p.depth=if let Some(at)=snap.or_else(||on_plane(&view,pixel,anchor,normal)) {z.dot(at-anchor)}else{
                let dy=pixel.y-state.initial_pixel[1];
                let a=view.world_at(Vec2::from_array(state.initial_pixel),anchor);
                let b=view.world_at(Vec2::from_array(state.initial_pixel)+Vec2::Y,anchor);
                dy*a.distance(b)
            };
            bounds(p,centered,fixed);
            if pressed||phase(t)=="CONFIRM" {
                let [sx,sy,sz]=p.half_extent;
                if sx<=0.||sy<=0.||sz<=0. {e.screen_set_modal(region,None);return Ok(CANCELLED);}
                let sign=p.depth.signum();
                let q=Quat::from_mat3(&Mat3::from_cols(x,y*sign,z*sign));
                let (rx,ry,rz)=q.to_euler(EulerRot::XYZ);
                let args=json!({"location":p.center,"rotation":[rx,ry,rz],"scale":p.half_extent});
                let result=primitive::add(SHAPES[p.primitive as usize].1,e,args.as_object().expect("placement arguments"),t)?;
                e.screen_set_modal(region,None);
                return Ok(result);
            }
        }
    }
    state.pixel=pixel.to_array();
    e.screen_set_modal(region,Some(state));
    Ok("RUNNING_MODAL")
}

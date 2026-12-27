use super::*;
use super::gesture::depth::Depth;
#[path = "primitive_modal.rs"]
mod modal;
use super::brush_input::{Curve,Jitter};
use ba_blend::grease_pencil::{self as gp,AttrType};
use glam::{EulerRot,Mat4,Quat,Vec2,Vec3};
use std::f32::consts::TAU;

type Record<'a> = ba_blend::Value<'a>;
const TYPES: [&str;6]=["LINE","POLYLINE","ARC","CURVE","BOX","CIRCLE"];

// Blender registers only an invoke callback and no poll; exec is pass-through.
pub(super) fn poll(_: &NativeEngine, _: &Targets, _: &str) -> bool {true}

pub(super) fn draw<const N: usize>(e: &mut NativeEngine,k: &Kw,t: &Targets,reports: &mut Reports) -> Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let ty=choice(k,"type",TYPES[N],&TYPES)?;
    let subdivision=operator_int(k,"subdivision",[6,6,62,62,3,94][N])?.max(0) as usize;
    let Some(event)=t.member_value("event") else {return Ok(CANCELLED);};
    let coord=|name: &str|event.get(name).and_then(Value::as_f64).map(|n|n as f32).filter(|n|n.is_finite()).ok_or_else(||ShimError::value(format!("event.{name} must be a finite number")));
    let start=Vec2::new(coord("mouse_region_x")?,coord("mouse_region_y")?);
    let path=event.get("path").and_then(Value::as_array).map_or(&[][..],Vec::as_slice);
    let end=if event.get("end_mouse_region_x").is_some() || event.get("end_mouse_region_y").is_some() {
        Some(Vec2::new(coord("end_mouse_region_x")?,coord("end_mouse_region_y")?))
    }else{None};
    if end.is_none() && path.is_empty() {return Ok(CANCELLED);}
    let modifiers=["shift","alt"].map(|key|event.get(key).and_then(Value::as_bool).unwrap_or(false));
    let Ok((object,data))=active(e,t) else {return Ok(CANCELLED);};
    let Ok(layer)=active_layer(e,t) else {reports.push("No active Grease Pencil layer".into());return Ok(CANCELLED);};
    if !e.gp_layer_editable(layer)? {
        reports.push("Active layer is locked or hidden".into()); return Ok(CANCELLED);
    }
    let scene=t.scene(e)?;
    let Some(brush)=super::super::sculpt_paint::brush_assets::ensure_active(e,t)? else {return Ok(CANCELLED);};
    let s=e.value(scene)?;
    let ts=settings(e,t)?;
    let Some(gp_paint)=ts.follow("gp_paint") else {return Ok(CANCELLED);};
    let paint=gp_paint.field("paint").ok_or_else(||ShimError::missing("Grease Pencil paint"))?;
    let b=e.value(brush)?;
    let g=b.follow("gpencil_settings");
    let flag=g.map_or(0,|v|v.int("flag"));
    let flag2=g.map_or(0,|v|v.int("flag2"));
    let jitter=if let Some(g)=g.filter(|_|flag&(1<<12)!=0) {
        let seed=event.get("seed").and_then(Value::as_u64).map_or_else(|| {
            let nanos=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            nanos as u32 ^ (nanos>>32) as u32
        },|v|v as u32);
        Some(Jitter::new(g,paint,b,seed))
    }else{None};
    let mut opacity_src=unified(paint,b,2).float("alpha");
    let fill_opacity=opacity_src;
    let size_settings=unified(paint,b,1);
    let locked=size_settings.int("flag") & (if b.int("unified_paint_flags")&1!=0 {1<<2}else{1<<20}) !=0;
    let mut size=if locked {size_settings.float("unprojected_size")}else{size_settings.int("size") as f32};
    let initial_size=b.int("size") as i32;
    let initial_opacity=b.float("alpha");
    let (unified_size,unified_opacity)=(b.int("unified_paint_flags")&1!=0,b.int("unified_paint_flags")&2!=0);
    let ui_scale=e.document().ids("USER").next().map_or(1.,|u|u.float("scale_factor").max(0.01));
    let stroke=flag2&(1<<12)!=0;
    let fill=flag2&(1<<13)!=0;
    let vertex=gp_paint.int("mode")==1;
    let [r,gc,bc]=unified(paint,b,8).floats::<3>("color");
    let color=[r,gc,bc,g.map_or(0.,|v|v.float("vertex_factor") as f32)];
    let softness=1.-g.map_or(0.,|v|v.float("hardness") as f32);
    let caps=g.map_or(0,|v|v.int("caps_type")) as u8;
    let flags=ts.int("gpencil_flags");
    let back=flags&4!=0;
    let merge=flags&(1<<5)!=0;
    let pins=g.and_then(|g|g.follow("material")).filter(|_|flag&(1<<13)!=0)
        .map(|m|e.find(Kind::Material,m.id_name())).transpose()?;
    let active_idx=e.value(object)?.int("actcol").saturating_sub(1) as usize;
    let slots=e.material_slots(object)?;
    let idx=if let Some(pinned)=pins {
        let slot=slots.iter().position(|&m|m==Some(pinned)).unwrap_or(slots.len());
        if slot==slots.len() {
            let o=e.value(object)?;
            if o.ptr("id.lib")!=0 || o.ptr("id.override_library")!=0 {
                reports.push("Cannot create new material on linked object".into());
                return Ok(CANCELLED);
            }
        }
        slot as i32
    } else if slots.get(active_idx).copied().flatten().is_some() { active_idx as i32 } else { -1 };
    let sensitivity=b.int("flag")&(1<<3)!=0;
    let strength=b.int("flag")&(1<<2)!=0;
    let sculpt=ts.field("gp_sculpt").ok_or_else(||ShimError::missing("Grease Pencil sculpt settings"))?;
    let pressure=if sculpt.int("flag")&2!=0 {Curve::read(sculpt.follow("cur_primitive"))}else{Curve::Constant(1.)};
    let sense=if sensitivity {Curve::read(g.and_then(|v|v.follow("curve_sensitivity")))}else{Curve::Constant(1.)};
    let work_alpha=if strength {Curve::read(g.and_then(|v|v.follow("curve_strength")))}else{Curve::Constant(1.)};
    let world=e.gp_layer_world(object,layer)?;
    let view=super::gesture::view(e,t)?;
    let align=ts.int("gpencil_v3d_align");
    let surface=(align&37)==5;
    let stroke_depth=(align&45)==9;
    let depth=if surface || stroke_depth {Some(Depth::new(e,t,view,surface,stroke_depth||align&128!=0,align&128!=0)?)}else{None};
    let place=Placement::new(view,world,s,ts,surface)?;
    let at=|p|place.at_depth(e,depth.as_ref(),p);
    let screen_pos=|p:Vec3|view.project(world.transform_point3(p)).ok_or_else(||ShimError::value("primitive control point is on the projection plane"));
    let parts=match ty{"CURVE"=>3,"ARC"|"CIRCLE"|"BOX"=>2,_=>1};
    let cyclic=matches!(ty,"BOX"|"CIRCLE");
    let Some(modal::Replay{controls,subdivision,diameter,strength})=modal::replay(
        ty,parts,start,end,path,modifiers,subdivision,initial_size,initial_opacity,ui_scale,at,screen_pos,
    )? else {return Ok(CANCELLED);};
    let new_size=(diameter!=initial_size).then_some(diameter);
    let new_alpha=(strength!=initial_opacity).then_some(strength);
    if let Some(diameter)=new_size && !unified_size {
        size=if locked {size*diameter as f32/initial_size.max(1) as f32}else{diameter as f32};
    }
    if let Some(alpha)=new_alpha && !unified_opacity {opacity_src=alpha;}
    let size=size*0.5;
    let steps=subdivision+1;
    let n=if ty=="BOX" {4*steps}else{(controls.len()-1)/parts*steps+1};
    if n>gp::MAX_POINTS {return Err(ShimError::range("primitive point budget"));}
    let mut pos=Vec::with_capacity(n);
    let mut radius=Vec::with_capacity(4*n);
    let mut opacity=Vec::with_capacity(4*n);
    let fill_color=color;
    let color=if vertex&&stroke {color}else{[0.;4]};
    let mut colors=Vec::with_capacity(16*n);
    let mut rotation=jitter.as_ref().filter(|j|j.rotation()).map(|_|Vec::with_capacity(4*n));
    let mut previous=None;
    let mut distance=0.;
    let local_scale=world.transform_vector3(Vec3::splat(1./3f32.sqrt())).length();
    let delta=view.inverse_perspective.x_axis.truncate().length()*2./view.size.x;
    for i in 0..n {
        let u=i as f32/steps as f32;
        let q=if controls.len()==1 {
            controls[0]
        }else if cyclic {
            let center=controls[1];
            let delta=controls[0]-center;
            if ty=="BOX" {
                let corners=[center+delta,center+delta*Vec2::new(-1.,1.),center-delta,center+delta*Vec2::new(1.,-1.)];
                let j=i/steps;
                corners[j].lerp(corners[(j+1)%4],u.fract())
            }else{let (s,c)=(i as f32/n as f32*TAU).sin_cos();center+delta*Vec2::new(s,c)}
        }else if i+1==n {*controls.last().unwrap()}
        else {
            let j=parts*(i/steps);
            let u=u.fract();
            let a=controls[j].lerp(controls[j+1],u);
            match parts {
                1=>a,
                2=>a.lerp(controls[j+1].lerp(controls[j+2],u),u),
                _=>{
                    let b=controls[j+1].lerp(controls[j+2],u);
                    let c=controls[j+2].lerp(controls[j+3],u);
                    a.lerp(b,u).lerp(b.lerp(c,u),u)
                }
            }
        };
        let p=at(q)?;
        let factor=pressure.value(i as f32/(n-1).max(1) as f32);
        let r=if locked { size } else {
            let w=view.clip(world.transform_point3(p)).w.abs();
            let w=if w<1e-6 { 1. } else { w };
            size*delta*w/local_scale
        };
        pos.push(p);
        let r=r*sense.value(factor);
        let a=opacity_src*work_alpha.value(factor);
        let (r,a,turn,c)=if let Some(jitter)=&jitter {
            if let Some(p)=previous {distance+=q.distance(p);}
            previous=Some(q);
            jitter.values(distance,factor,r,a,color)
        }else{(r,a,0.,color)};
        radius.extend_from_slice(&r.to_le_bytes());
        opacity.extend_from_slice(&a.to_le_bytes());
        colors.extend(c.into_iter().flat_map(f32::to_le_bytes));
        if let Some(rotation)=&mut rotation{rotation.extend(turn.to_le_bytes());}
    }
    let (turn,offset,uv_scale)=place.texture(start,&pos,at)?;
    let Some(drawing)=e.gp_auto_key_draw(data,layer,scene,false,true)? else {
        reports.push("No Grease Pencil frame to draw on".into());
        return Ok(CANCELLED);
    };
    if let Some(material)=pins.filter(|_|idx as usize==slots.len()) {e.gp_append_object_materials(object,data,&[material],false)?;}
    let d=e.value(drawing)?;
    let attr=|name| gp::attr(d,gp::GEOMETRY,name);
    let p=|key,ty,bytes|(key,AttrType(ty),0,n,bytes);
    let c=|key,ty,bytes|(key,AttrType(ty),4,1,bytes);
    let coords=pos.into_iter().flat_map(|p| p.to_array().into_iter().flat_map(f32::to_le_bytes)).collect();
    let mut columns=vec![p("position",7,coords),p("radius",5,radius),p("opacity",5,opacity),
        p("vertex_color",10,colors),
        c("curve_type",1,vec![1]),c("cyclic",0,vec![u8::from(cyclic)]),c("material_index",3,idx.to_le_bytes().to_vec()),
        c("softness",5,softness.to_le_bytes().to_vec()),c("u_scale",5,1f32.to_le_bytes().to_vec()),
        c("uv_rotation",5,turn.to_le_bytes().to_vec()),c("uv_translation",6,bytes(offset.to_array())),c("uv_scale",6,bytes(uv_scale.to_array()))];
    if let Some(rotation)=rotation{columns.push(p("rotation",5,rotation));}
    if !stroke { columns.push(c("hide_stroke",0,vec![1])); }
    if fill {
        let id=super::stroke::next_fill_id(d)?;
        columns.push(c("fill_id",3,id.to_le_bytes().to_vec()));
        if fill_opacity<1. || attr("fill_opacity").is_some() { columns.push(c("fill_opacity",5,fill_opacity.to_le_bytes().to_vec())); }
        if vertex {columns.push(c("fill_color",10,bytes(fill_color)));}
    }
    for name in ["start_cap","end_cap"] { if caps!=0 || attr(name).is_some() { columns.push(c(name,1,vec![caps])); } }
    e.gp_insert_stroke_columns(drawing,n,back,&columns)?;
    if new_size.is_some() || new_alpha.is_some() {e.gp_primitive_brush(brush,new_size,new_alpha)?;}
    if merge {e.gp_merge_primitive_endpoints(drawing,back,|p|view.project(world.transform_point3(p)))?;}
    Ok(FINISHED)
}
fn bytes<const N:usize>(data:[f32;N])->Vec<u8> { data.into_iter().flat_map(f32::to_le_bytes).collect() }
pub(super) fn unified<'a>(p:Record<'a>,b:Record<'a>,mask:i64)->Record<'a> {
    if b.int("unified_paint_flags")&mask!=0 { p.field("unified_paint_settings").unwrap_or(b) } else { b }
}

fn path_point(v:&Value)->Rna<Vec2> {
    let get=|name|v.get(name).and_then(Value::as_f64).map(|u|u as f32).filter(|u|u.is_finite())
        .ok_or_else(||ShimError::value(format!("event path {name} must be a finite number")));
    Ok(Vec2::new(get("x")?,get("y")?))
}

fn snap_delta(ty:&str,d:Vec2,shift:bool)->Vec2 {
    if !shift {return d;}
    let sign=d.to_array().map(|n|if n==0. {0.}else{n.signum()});
    let m=match ty {
        "BOX"=>Vec2::splat(d.abs().max_element()),
        "CIRCLE"=>Vec2::splat(d.length()*std::f32::consts::FRAC_1_SQRT_2),
        _=>Vec2::from_array(d.abs().normalize_or_zero().to_array().map(|n|if n>0.38268343 {1.}else if n==0.38268343 {0.5}else{0.})).normalize_or_zero()*d.length(),
    };
    Vec2::from_array(sign)*m
}

pub(super) struct Placement {inv:Mat4,world_inv:Mat4,size:Vec2,loc:Vec3,normal:Vec3,axis:i64,cursor:Mat4,offset:f32}
impl Placement {
    pub(super) fn new(view:View,world:Mat4,s:Record<'_>,ts:Record<'_>,surface:bool)->Rna<Self> {
        let inv=world.inverse();
        if !inv.is_finite() { return Err(ShimError::value("singular layer transform")); }
        let align=ts.int("gpencil_v3d_align");
        let cursor=cursor(s);
        let origin=if align&1==0 { Vec3::ZERO } else if align&32!=0 { cursor.w_axis.truncate() } else { world.w_axis.truncate() };
        let axis=ts.int("gp_sculpt.lock_axis");
        let normal=match if surface {0}else{axis} {
            0=>view.inverse_view.z_axis.truncate(),
            1..=3=>inv.transpose().transform_vector3([Vec3::X,Vec3::Y,Vec3::Z][axis as usize-1]),
            4=>cursor.z_axis.truncate(),
            _=>return Err(ShimError::value("invalid drawing axis")),
        };
        Ok(Self{inv:view.inverse_perspective,world_inv:inv,size:view.size,loc:origin,normal,axis,cursor,
            offset:if surface{ts.float("gpencil_surface_offset")}else{0.}})
    }
    pub(super) fn at_depth(&self,e:&NativeEngine,depth:Option<&Depth>,p:Vec2)->Rna<Vec3> {
        if let Some(depth)=depth && let Some(z)=depth.sample(e,p.trunc(),4)? {
            let hit=depth.unproject(p.trunc(),z);
            let ray=(depth.unproject(p,0.)-depth.unproject(p,-1.)).normalize_or_zero();
            return Ok(self.world_inv.transform_point3(hit-ray*self.offset));
        }
        self.at(p)
    }
    pub(super) fn at_known_depth(&self,view:View,mouse:Vec2,depth:f32)->Vec3{
        let hit=view.unproject(mouse,depth);
        let ray=if self.offset!=0.{(hit-view.unproject(mouse,-1.)).normalize_or_zero()}else{Vec3::ZERO};
        self.world_inv.transform_point3(hit-ray*self.offset)
    }
    pub(super) fn at(&self,mouse:Vec2)->Rna<Vec3> {
        let xy=mouse/self.size*2.-Vec2::ONE;
        let start=self.inv.project_point3(xy.extend(-1.));
        let end=self.inv.project_point3(xy.extend(0.));
        let ray=end-start;
        let d=self.normal.dot(ray);
        if d==0. || !d.is_finite() { return Err(ShimError::value("drawing plane is parallel to the viewport ray")); }
        Ok(self.world_inv.transform_point3(start+ray*(self.normal.dot(self.loc-start)/d)))
    }
    pub(super) fn texture(&self,start:Vec2,p:&[Vec3],project:impl Fn(Vec2)->Rna<Vec3>)->Rna<(f32,Vec2,Vec2)> {
        let mut origin=project(start)?;
        let (u,v)=match self.axis {
            0=>((project(start+Vec2::new(self.size.x,0.))?-origin).normalize_or_zero(),(project(start+Vec2::new(0.,self.size.y))?-origin).normalize_or_zero()),
            1=>(Vec3::Y,Vec3::Z),2=>(Vec3::X,Vec3::Z),3=>(Vec3::X,Vec3::Y),
            _=>{ origin=self.cursor.w_axis.truncate(); (self.cursor.x_axis.truncate(),self.cursor.y_axis.truncate()) }
        };
        Ok(NativeEngine::gp_stroke_texture(p,[u.extend(-u.dot(origin)),v.extend(-v.dot(origin))]))
    }
}
pub(super) fn cursor(s:Record<'_>)->Mat4 {
    let q=match s.int("cursor.rotation_mode") {
        0=>{let [w,x,y,z]=s.floats("cursor.rotation_quaternion"); Quat::from_xyzw(x,y,z,w).normalize()}
        -1=>Quat::from_axis_angle(Vec3::from_array(s.floats("cursor.rotation_axis")).normalize_or_zero(),s.float("cursor.rotation_angle") as f32),
        n=>{let [x,y,z]=s.floats("cursor.rotation_euler"); Quat::from_euler([EulerRot::XYZ,EulerRot::XZY,EulerRot::YXZ,EulerRot::YZX,EulerRot::ZXY,EulerRot::ZYX][(n-1).clamp(0,5) as usize],x,y,z)}
    };
    Mat4::from_rotation_translation(q,Vec3::from_array(s.floats("cursor.location")))
}

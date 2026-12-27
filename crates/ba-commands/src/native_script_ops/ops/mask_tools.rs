use super::*;
use super::super::{clip_mask, data_blocks::operator_int};
use clip_mask::{markers::{event_point,exact_or_previous,lasso,path},vector};
use ba_core::blend_bridge::mask_pose::MaskShape;
use glam::Vec2;

const FINISHED:&str="FINISHED";
const CANCELLED:&str="CANCELLED";
fn status(on:bool)->&'static str{if on{FINISHED}else{CANCELLED}}
pub(super) fn visible(e:&NativeEngine,t:&Targets,m:&str)->bool{visible_editor(e,t,m)&&mask(e,t).is_ok()}
pub(super) fn has_layers(e:&NativeEngine,t:&Targets,m:&str)->bool{has_mask(e,t,m)&&mask(e,t).and_then(|h|e.value(h)).is_ok_and(|v|v.int("masklay_tot")>0)}
pub(super) fn clip_mask_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{
    has_mask(e,t,m)&&mask_space(e,t).and_then(|h|e.value(h).ok()).is_some_and(|v|v.ty()=="SpaceClip")
}
pub(super) fn can_paste(e:&NativeEngine,t:&Targets,m:&str)->bool{visible(e,t,m)&&e.mask_clipboard_available()}
pub(super) fn clipboard<const PASTE:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let mask=mask(e,t)?;
    let layer=if let Some(layer)=active_layer(e,mask)?{layer}else if PASTE{e.vse_mask_child(mask,"")?}else{return Ok(CANCELLED);};
    if PASTE{e.mask_paste_splines(mask,layer)?;}else{e.mask_copy_splines(layer)?;}
    Ok(FINISHED)
}
pub(super) fn layer_move(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let d=if choice(k,"direction","UP",&["UP","DOWN"])?=="UP"{-1}else{1};
    Ok(status(e.mask_move_layer(mask(e,t)?,d)?))
}
pub(super) fn reveal(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    Ok(status(e.mask_reveal(mask(e,t)?,operator_bool(k,"select",true)?)?))
}
pub(super) fn selected<const CLEAR:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    Ok(status(e.mask_edit_selected(mask(e,t)?,CLEAR)?))
}
pub(super) fn shape<const A:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let now=e.value(t.scene(e)?)?.int("r.cfra") as i32;
    Ok(status(e.mask_shape_edit(mask(e,t)?,now,A,operator_bool(k,"location",true)?,operator_bool(k,"feather",true)?)?))
}
fn movie_dimensions(e:&NativeEngine,c:Handle)->Rna<Vec2>{
    Ok(ba_core::blend_bridge::motion_tracking::mask_clip_extent(e.value(c)?).as_vec2().max(Vec2::ONE))
}
pub(super) fn parent<const SET:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let m=mask(e,t)?;
    if !SET{e.mask_set_parent(m,None)?;return Ok(FINISHED);}
    let c=clip_mask::clip(e,t)?;let o=clip_mask::active(e,c)?;let f=clip_mask::frame(e,t,c)?;let v=e.value(o)?;
    let name=v.string("name").to_owned();
    let (name2,ty,point,corners)=if let Some(tr)=v.follow("active_track"){
        let Some(m)=exact_or_previous(tr,f)else{return Ok(CANCELLED);};
        let dim=movie_dimensions(e,c)?;
        let p=Vec2::from_array(m.floats("pos"))+Vec2::from_array(tr.floats("offset"));
        (tr.string("name").to_owned(),0,((p-Vec2::splat(0.5))*dim/dim.max_element()+Vec2::splat(0.5)).to_array(),[0.;8])
    }else if let Some(tr)=v.follow("active_plane_track"){
        let Some(m)=exact_or_previous(tr,f)else{return Ok(CANCELLED);};
        (tr.string("name").to_owned(),1,[0.;2],m.floats::<8>("corners"))
    }else{return Ok(CANCELLED);};
    e.mask_set_parent(m,Some((c,&name,&name2,ty,point,corners)))?;Ok(FINISHED)
}

struct Mapping{offset:Vec2,scale:Vec2}
impl Mapping{
    fn context(e:&NativeEngine,t:&Targets)->Rna<Self>{
        let s=t.member("space_data").or_else(||t.area_space(e).map(|v|v.1)).ok_or_else(||ShimError::missing("no Mask Editor"))?;
        let v=e.value(s)?;
        let region=t.region.or_else(||t.area.and_then(|a|e.ptr(a,"regionbase.first").ok().flatten()));
        // A region that was never drawn has an empty view; Blender's pixel
        // scale is then 0/0 and no point or feather is ever within reach.
        let unviewed=match region{
            Some(r)=>{let r=e.value(r)?;!(r.float("v2d.cur.xmax")>r.float("v2d.cur.xmin")&&r.float("v2d.cur.ymax")>r.float("v2d.cur.ymin"))}
            None=>false,
        };
        if unviewed&&v.ty()!="SpaceSeq"{return Ok(Self{offset:Vec2::ZERO,scale:Vec2::NAN});}
        if v.ty()=="SpaceClip"{
            let c=clip_mask::clip(e,t)?;
            let dim=movie_dimensions(e,c)?;let scale=dim/dim.max_element();
            let lower=[0.5-0.5/scale.x,0.5-0.5/scale.y];
            let upper=[0.5+0.5/scale.x,0.5+0.5/scale.y];
            let a=Vec2::from_array(clip_mask::view::clip_to_screen(e,t,c,lower)?);
            let b=Vec2::from_array(clip_mask::view::clip_to_screen(e,t,c,upper)?);
            return Ok(Self{offset:a,scale:(b-a).max(Vec2::ONE)});
        }
        let sequencer=v.ty()=="SpaceSeq";
        let image=if sequencer{None}else{e.ptr(s,"image")?};
        let size=if let Some(h)=image{
            if let Ok(pixels)=e.image_pixels(h){Vec2::new(pixels.width as f32,pixels.height as f32)}
            else{let i=e.value(h)?;Vec2::new(i.int("gen_x").max(1) as f32,i.int("gen_y").max(1) as f32)}
        }else{Vec2::splat(256.)};
        let dims=size/size.max_element();
        if let Some(r)=region{
            let r=e.value(r)?;
            let min=Vec2::new(r.float("v2d.cur.xmin"),r.float("v2d.cur.ymin"));let max=Vec2::new(r.float("v2d.cur.xmax"),r.float("v2d.cur.ymax"));
            let low=Vec2::new(r.int("v2d.mask.xmin") as f32,r.int("v2d.mask.ymin") as f32);
            let high=Vec2::new(r.int("v2d.mask.xmax") as f32,r.int("v2d.mask.ymax") as f32);
            let win=if high.cmpgt(low).all(){high-low+Vec2::ONE}else{Vec2::new(r.int("winx") as f32,r.int("winy") as f32)};
            if max.cmpgt(min).all()&&win.cmpgt(Vec2::ZERO).all(){
                let m=win/(max-min);
                if sequencer{return Ok(Self{offset:low-m*min,scale:m});}
                let offset=low+m*((Vec2::ONE-Vec2::ONE/dims)*0.5-min);
                return Ok(Self{offset,scale:m/dims});
            }
        }
        Ok(Self{offset:(size-Vec2::splat(size.max_element()))*0.5,scale:Vec2::splat(size.max_element())})
    }
    fn screen(&self,v:Vec2)->Vec2{self.offset+self.scale*v}
    fn norm(&self,v:[f32;2])->[f32;2]{((Vec2::from_array(v)-self.offset)/self.scale).to_array()}
}
fn loc(m:&Mapping,t:&Targets,k:&Map<String,Value>)->Rna<[f32;2]>{
    if t.invoked()&&let Some(p)=t.member_value("event").and_then(|v|v.get("mask_location")){
        return serde_json::from_value(p.clone()).map_err(|_|ShimError::value("mask_location must be a coordinate pair"));
    }
    if t.invoked()&& let Some(p)=event_point(t,false){return Ok(m.norm(p));}
    vector(k,"location",[0.;2])
}
fn delta(m:&Mapping,t:&Targets)->[f32;2]{
    if let Some(delta)=t.member_value("event").and_then(|v|v.get("mask_delta"))
        .and_then(|p|serde_json::from_value(p.clone()).ok()){return delta;}
    event_point(t,false).zip(event_point(t,true)).map_or([0.;2],|(a,b)|((Vec2::from_array(b)-Vec2::from_array(a))/m.scale).to_array())
}
pub(super) fn curve<const C:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    if C!=0&&!t.invoked(){return Ok("PASS_THROUGH");}
    let mapping=Mapping::context(e,t)?;let m=mask(e,t)?;
    let p=loc(&mapping,t,k)?;let d=delta(&mapping,t);
    let mut action=C;
    if C==2{
        if event_point(t,false).is_none(){return Ok("PASS_THROUGH");}
        let _=operator_bool(k,"is_new_point",false)?;
        if operator_bool(k,"slide_feather",false)?{action=3;}
    }
    if C==4&&event_point(t,false).is_none(){return Ok("PASS_THROUGH");}
    let scene=e.value(t.scene(e)?)?;
    let frame=scene.int("r.cfra") as f32+scene.float("r.subframe");
    let autokey=scene.follow("toolsettings").is_some_and(|v|v.int("autokey_mode")&1!=0);
    let found=e.mask_edit_curve(m,p,mapping.scale.to_array(),action,d,frame,autokey)?;
    if found && C!=0 && event_point(t,true).is_none(){return Ok("RUNNING_MODAL");}
    if !found&&action==3 {
        if t.member_value("event").and_then(|v|v.get("mask_location")).is_some(){return Ok("CANCELLED");}
        return Ok(status(e.mask_edit_curve(m,p,mapping.scale.to_array(),2,d,frame,false)?));
    }
    Ok(if C!=0&&!found{"PASS_THROUGH"}else{status(found)})
}
pub(super) fn add_vertex(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    add::<false>(e,k,t,false)
}
pub(super) fn add_slide<const FEATHER:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let id=if FEATHER{"MASK_OT_add_feather_vertex"}else{"MASK_OT_add_vertex"};
    let no_args=Map::new();let props=k.get(id).and_then(Value::as_object).unwrap_or(&no_args);
    add::<FEATHER>(e,props,t,true)
}
fn add<const FEATHER:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,slide:bool)->Rna<&'static str>{
    let mapping=Mapping::context(e,t)?;let p=loc(&mapping,t,k)?;
    let m=match mask(e,t){Ok(h)=>h,Err(err) if FEATHER=>return Err(err),Err(_)=>{
        let h=e.vse_mask_new("")?;let s=t.member("space_data").or_else(||t.area_space(e).map(|v|v.1)).ok_or_else(||ShimError::missing("mask space"))?;
        e.vse_mask_editor_assign(s,h)?;h
    }};
    let scene=e.value(t.scene(e)?)?;
    let frame=scene.int("r.cfra") as f32+scene.float("r.subframe");
    let found=e.mask_edit_curve(m,p,mapping.scale.to_array(),if FEATHER{0}else{1},if slide{delta(&mapping,t)}else{[0.;2]},frame,false)?;
    if slide&&found&&t.invoked()&&event_point(t,true).is_none(){return Ok("RUNNING_MODAL");}
    Ok(status(found))
}
pub(super) fn select<const S:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let m=mask(e,t)?;let mapping=Mapping::context(e,t)?;
    let pos=if S==0{mapping.screen(Vec2::from_array(loc(&mapping,t,k)?))}else{Vec2::from_array(event_point(t,false).unwrap_or([0.;2]))};
    let (mut lo,mut hi)=(Vec2::ZERO,Vec2::ZERO);
    if S==1{
        if t.invoked()&&!k.contains_key("xmin"){
            let Some(end)=event_point(t,true)else{return Ok("RUNNING_MODAL");};let end=Vec2::from_array(end);
            lo=pos.min(end);hi=pos.max(end);
        }else{
            lo=Vec2::new(operator_int(k,"xmin",0)? as f32,operator_int(k,"ymin",0)? as f32);
            hi=Vec2::new(operator_int(k,"xmax",0)? as f32,operator_int(k,"ymax",0)? as f32);
        }
    }
    let radius=if S==2{operator_int(k,"radius",25)?.max(1) as f32}else{0.};
    let target=if S==2{Vec2::new(operator_int(k,"x",pos.x as i32)? as f32,operator_int(k,"y",pos.y as i32)? as f32)}else{pos};
    let path=if S==3{path(k,t)}else{Vec::new()};
    if S==3&&path.is_empty(){return Ok(if t.invoked(){"RUNNING_MODAL"}else{"PASS_THROUGH"});}
    if S==4&&(!t.invoked()||event_point(t,false).is_none()){return Ok("PASS_THROUGH");}
    let mut hits=Vec::new();let mut best=None;
    let scene=e.value(t.scene(e)?)?;
    let frame=scene.int("r.cfra") as f32+scene.float("r.subframe");
    for l in e.value(m)?.list("masklayers").filter(|l|(l.int("visibility_flag")|l.int("restrictflag"))&3==0){
        let count=l.list("splines").map(|s|s.int("tot_point").max(0) as usize).sum();
        let pose=MaskShape::evaluate(l,frame,count);
        let mut start=0;
        for spline in l.list("splines"){
            let count=spline.int("tot_point").max(0) as usize;
            for (i,(vertex,_)) in MaskShape::spline(pose.as_ref(),start,spline,frame).into_iter().enumerate(){
                let pixels=vertex.handles.map(|point|mapping.screen(Vec2::from_array(point)));
                let [a,b,c]=pixels;
                if S==0||S==4{
                    for (j,v) in [(1,b),(0,a),(2,c)]{let d=v.distance_squared(pos);if d<19.*19.&&best.is_none_or(|(prev,_,_,_)|d<prev){best=Some((d,spline,i,j));}}
                }else{
                    let inside=|p:Vec2|match S{1=>p.cmpge(lo).all()&&p.cmple(hi).all(),2=>p.distance_squared(target)<=radius*radius,_=>lasso(p,&path)};
                    if inside(b){hits.push((spline.old(),i,7));}
                }
            }
            start+=count;
        }
    }
    let mut active=None;let op;
    if S==0||S==4{
        if let Some((_,s,i,h))=best{
            let extend=operator_bool(k,"extend",false)?;
            let deselect=operator_bool(k,"deselect",false)?;
            let toggle=operator_bool(k,"toggle",false)?;
            let hit=if h==1{7}else{1<<h};
            let selected=s.array("points").nth(i).is_some_and(|p|{
                ["bezt.f1","bezt.f2","bezt.f3"].into_iter().enumerate().any(|(j,path)|hit&(1<<j)!=0&&p.int(path)&1!=0)
            });
            if S==0&&t.invoked()&&selected&&!extend&&!deselect&&!toggle&&operator_bool(k,"select_passthrough",false)?{
                return Ok("PASS_THROUGH");
            }
            op=if extend{"ADD"}else if deselect||toggle&&selected{"SUB"}else if S==4||toggle{"ADD"}else{"SET"};
            if S==4{hits.extend(s.array("points").enumerate().map(|(i,_)|(s.old(),i,7)));}
            else{hits.push((s.old(),i,hit));}
            active=Some((s.old(),i));
        }else{
            if S==4{return Ok("PASS_THROUGH");}
            let deselect_all=operator_bool(k,"deselect_all",false)?;
            if deselect_all || !(operator_bool(k,"extend",false)? || operator_bool(k,"deselect",false)? || operator_bool(k,"toggle",false)?) {
                e.mask_select(m,&[],"SET",None)?;
            }
            return Ok(if deselect_all{"FINISHED|PASS_THROUGH"}else{"PASS_THROUGH"});
        }
    }else{op=choice(k,"mode","SET",&["SET","ADD","SUB"])?;}
    let any=!hits.is_empty();
    hits.sort_unstable_by_key(|v|(v.0,v.1));
    e.mask_select(m,&hits,op,active)?;
    if S==0{return Ok("FINISHED|PASS_THROUGH");}
    Ok(status(S==3||S==4||op=="SET"||any))
}

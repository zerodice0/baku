//! UV editing on explicit UV coordinates, without a window or mouse event.

use super::{Handle, NativeEngine, Op, Rna, ShimError, Targets, choice};
use super::uv::{edit_uv, flags, set_flags, setting_int};
use super::mesh_edit::edit_objects;
use ba_blend::mesh::Mesh;
use ba_core::{bmesh::{EditSelection, uv::Topology}, dom::MeshAttributeDomain as Domain};
use glam::DVec2;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, ops::Range};

mod clipboard;
mod coordinates;
mod cursor;

type Kw=Map<String,Value>;
const OK:Rna<&str>=Ok("FINISHED");
const CANCEL:Rna<&str>=Ok("CANCELLED");
const VERT:&str=".uv_select_vert";
const EDGE:&str=".uv_select_edge";
const FACE:&str=".uv_select_face";

#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::{Kind, MeshAttributeType, MeshAttributeValues};

    #[test]
    fn parity_background_uv_clipboard_restores_selected_island_only() -> Rna<()> {
        let mut e=NativeEngine::new()?;
        e.mesh_upload("Patch",&[0.,0.,0., 1.,0.,0., 1.,1.,0., 0.,1.,0.,
            2.,0.,0., 3.,0.,0., 3.,1.,0., 2.,1.,0.],&[0,1,2,3,4,5,6,7],&[4,4],false)?;
        let object=e.find(Kind::Object,"Patch")?;
        let mesh=e.ptr(object,"data")?.unwrap();
        e.set_i32(object,"mode",1)?;
        let settings=e.ptr(e.active_scene()?,"tool_settings")?.unwrap();
        e.set_json(settings,"use_uv_select_sync",json!(false))?;
        e.set_json(settings,"uv_select_mode",json!("VERTEX"))?;
        e.mesh_set_select_mode(4)?;
        e.foreach_set_ints(mesh,"polygons","select",&[1,1])?;
        let uv=[0.,0., 0.5,0., 0.5,0.5, 0.,0.5, 1.,0., 1.5,0., 1.5,0.5, 1.,0.5];
        e.mesh_attribute_set(mesh,"Atlas",Domain::Corner,MeshAttributeType::Float2,
            MeshAttributeValues::Floats(&uv))?;
        set_flags(&mut e,mesh,VERT,Domain::Corner,&[true,true,true,true,false,false,false,false])?;
        let target=Targets{override_active:Some(object),..Targets::default()};
        let k=Kw::new();
        assert_eq!(clipboard::copy(&mut e,&k,&target)?,"FINISHED");
        let moved=uv.map(|v|v+2.);
        e.mesh_attribute_set(mesh,"Atlas",Domain::Corner,MeshAttributeType::Float2,
            MeshAttributeValues::Floats(&moved))?;
        assert_eq!(clipboard::paste(&mut e,&k,&target)?,"FINISHED");
        let after=e.foreach_get_floats(mesh,"uv_layers","Atlas.uv",2)?;
        assert_eq!(&after[..8],&uv[..8]);
        assert_eq!(&after[8..],&moved[8..]);
        Ok(())
    }

    #[test]
    fn parity_background_uv_align_and_weld_only_selected_corners() -> Rna<()> {
        let mut e=NativeEngine::new()?;
        e.mesh_upload("Patch",&[0.,0.,0.,1.,0.,0.,1.,1.,0.,0.,1.,0.],&[0,1,2,3],&[4],false)?;
        let ob=e.find(Kind::Object,"Patch")?;
        let mesh=e.ptr(ob,"data")?.unwrap();
        e.set_i32(ob,"mode",1)?;
        let scene=e.active_scene()?;
        let settings=e.ptr(scene,"tool_settings")?.unwrap();
        e.set_json(settings,"use_uv_select_sync",json!(false))?;
        e.set_json(settings,"uv_select_mode",json!("VERTEX"))?;
        e.mesh_set_select_mode(4)?;
        e.foreach_set_ints(mesh,"polygons","select",&[1])?;
        e.mesh_attribute_set(mesh,"Atlas",Domain::Corner,MeshAttributeType::Float2,
            MeshAttributeValues::Floats(&[0.,0.,0.5,0.,0.5,0.5,0.,0.5]))?;
        set_flags(&mut e,mesh,VERT,Domain::Corner,&[true,true,true,false])?;
        let target=Targets{override_active:Some(ob),..Targets::default()};
        let k=json!({"axis":"ALIGN_Y","position_mode":"MAX"});
        assert_eq!(align(&mut e,k.as_object().unwrap(),&target)?,"FINISHED");
        assert_eq!(e.foreach_get_floats(mesh,"uv_layers","Atlas.uv",2)?,[0.,0.5,0.5,0.5,0.5,0.5,0.,0.5]);
        assert_eq!(weld(&mut e,&Kw::new(),&target)?,"FINISHED");
        assert_eq!(e.foreach_get_floats(mesh,"uv_layers","Atlas.uv",2)?,[0.25,0.5,0.25,0.5,0.25,0.5,0.,0.5]);
        assert_eq!(flags(&e,mesh,VERT,4)?,[true,true,true,false]);
        Ok(())
    }
}

macro_rules! uvop {
    ($id:literal,$run:expr $(,$key:literal)*)=>{
        Op{id:concat!("uv.",$id),keys:&[$($key),*],poll:edit_uv,run:|e,k,t,_|($run)(e,k,t)}
    }
}

pub(super) const OPS:&[Op]=&[
    uvop!("align", align,"axis","position_mode"),
    uvop!("weld", weld),
    uvop!("remove_doubles", coordinates::merge,"threshold","use_unselected","use_shared_vertex"),
    uvop!("move_on_axis", coordinates::move_axis,"type","axis","distance"),
    uvop!("copy_mirrored_faces", coordinates::copy_mirrored,"mesh_axis","uv_axis","precision"),
    uvop!("copy", clipboard::copy),
    uvop!("paste", clipboard::paste),
    Op{id:"uv.cursor_set",keys:&["location"],poll:cursor::set_poll,run:|e,k,t,_|cursor::set(e,k,t)},
    Op{id:"uv.snap_cursor",keys:&["target"],poll:cursor::poll,run:|e,k,t,_|cursor::snap(e,k,t)},
    uvop!("hide", hide,"unselected"),
    uvop!("reveal", reveal,"select"),
    uvop!("mark_seam", mark_seam,"clear"),
    uvop!("rip", rip,"mirror","release_confirm","use_accurate","location"),
    uvop!("rip_move", rip_move,"UV_OT_rip","TRANSFORM_OT_translate"),
    uvop!("select_all", select_all,"action"),
    uvop!("select_by_winding", select_winding,"winding","extend"),
    uvop!("select_linked", |e,k,t|select_linked(e,k,t,false),"delimit"),
    uvop!("select_linked_pick", |e,k,t|select_linked(e,k,t,true),"extend","deselect","delimit","location"),
    uvop!("select_overlap", select_overlap,"extend"),
    uvop!("select_pinned", select_pinned),
    uvop!("select_split", select_split),
    uvop!("select_tile", select_tile,"extend","tile"),
];

fn flag(k:&Kw,key:&str)->Rna<bool>{
    k.get(key).map_or(Ok(false),|v|v.as_bool().ok_or_else(||ShimError::value(format!("'{key}={v}' expects a boolean"))))
}

fn location(k:&Kw,key:&str)->Rna<DVec2>{
    let Some(v)=k.get(key)else{return Ok(DVec2::ZERO)};
    let invalid=||ShimError::value(format!("'{key}={v}' expects two finite coordinates"));
    let a=v.as_array().filter(|a|a.len()==2).ok_or_else(invalid)?;
    let x=a[0].as_f64().filter(|n|(*n as f32).is_finite()).ok_or_else(invalid)?;
    let y=a[1].as_f64().filter(|n|(*n as f32).is_finite()).ok_or_else(invalid)?;
    Ok(DVec2::new(x,y))
}

#[derive(Clone,Copy)]
struct Settings{sync:bool,mode:u8,mesh_mode:u8}
impl Settings{
    fn read(e:&NativeEngine)->Rna<Self>{
        let bits=setting_int(e,"uv_flag",1)?;
        let sync=bits&1!=0;
        let mesh_mode=e.mesh_select_mode()?;
        let mode=if sync{mesh_mode & mesh_mode.wrapping_neg()}else if bits&4!=0{8}else{setting_int(e,"uv_selectmode",1)?.max(1) as u8};
        Ok(Self{sync,mode,mesh_mode})
    }
}

struct Uv{
    handle:Handle,
    mesh:Mesh,
    selection:EditSelection,
    visible:Vec<bool>,
    verts:Vec<bool>,
    edges:Vec<bool>,
    faces:Vec<bool>,
    coords:Vec<DVec2>,
    layer:String,
}

fn load(e:&NativeEngine,t:&Targets,s:Settings)->Rna<Vec<Uv>>{
    let mut work=Vec::new();
    for ob in edit_objects(e,t)?{
        let Some(h)=e.ptr(ob,"data")?else{continue};
        let mesh=e.mesh_read(h)?;
        let name=e.value(h)?.string("active_uv_map_attribute");
        let Some(layer)=mesh.uv_map(name).or_else(||mesh.uv_maps.first())else{continue};
        let coords=layer.values.iter().map(|v|DVec2::new(v[0].into(),v[1].into())).collect();
        let layer=layer.name.clone();
        let selection=e.mesh_edit_selection(h)?;
        let visible=(0..mesh.face_count()).map(|i|selection.hidden[2][i]==0 && (s.sync||selection.flags[2][i]!=0)).collect();
        let n=mesh.corner_verts.len();
        let verts=if s.sync{mesh.corner_verts.iter().map(|&v|selection.flags[0][v as usize]!=0).collect()}else{flags(e,h,VERT,n)?};
        let edges=if s.sync{mesh.corner_edges.iter().map(|&v|selection.flags[1][v as usize]!=0).collect()}else{flags(e,h,EDGE,n)?};
        let faces=if s.sync{selection.flags[2].iter().map(|&n|n!=0).collect()}else{flags(e,h,FACE,mesh.face_count())?};
        work.push(Uv{handle:h,mesh,selection,visible,verts,edges,faces,coords,layer});
    }
    Ok(work)
}

impl Uv{
    fn range(&self,f:usize)->Range<usize>{self.mesh.face_offsets[f] as usize..self.mesh.face_offsets[f+1] as usize}
    fn selected(&self,f:usize,l:usize,s:Settings)->bool{
        match s.mode{
            4|8=>self.faces[f],
            2=>{let r=self.range(f);let prev=if l==r.start{r.end-1}else{l-1};self.edges[l]||self.edges[prev]},
            _=>self.verts[l],
        }
    }
    fn selected_loops(&self,s:Settings)->impl Iterator<Item=usize>+'_ {
        self.visible.iter().enumerate().filter(|(_,yes)|**yes).flat_map(move|(f,_)|self.range(f).filter(move|&l|self.selected(f,l,s)))
    }
    fn select_face(&mut self,f:usize,on:bool){
        let r=self.range(f);
        self.verts[r.clone()].fill(on);
        self.edges[r].fill(on);
        self.faces[f]=on;
    }
    fn deselect_visible(&mut self){for f in 0..self.visible.len(){if self.visible[f]{self.select_face(f,false);}}}
    fn flush_vertices(&mut self){
        for f in 0..self.visible.len(){
            if !self.visible[f]{continue}
            let r=self.range(f);
            self.faces[f]=self.verts[r.clone()].iter().all(|&v|v);
            for l in r.clone(){
                let next=if l+1==r.end{r.start}else{l+1};
                self.edges[l]=self.verts[l]&&self.verts[next];
            }
        }
    }
    fn save_flags(&self,e:&mut NativeEngine)->Rna<()>{
        for (key,domain,next) in [(VERT,Domain::Corner,&self.verts),(EDGE,Domain::Corner,&self.edges),(FACE,Domain::Face,&self.faces)]{
            if flags(e,self.handle,key,next.len())? != *next{set_flags(e,self.handle,key,domain,next)?;}
        }
        Ok(())
    }
    fn save_selection(&mut self,e:&mut NativeEngine,s:Settings)->Rna<()>{
        if s.sync {
            self.selection.flags.iter_mut().for_each(|v|v.fill(0));
            for f in 0..self.visible.len(){
                if !self.visible[f]{continue}
                self.selection.flags[2][f]=i32::from(self.faces[f]);
                for l in self.range(f){
                    self.selection.flags[0][self.mesh.corner_verts[l] as usize]|=i32::from(self.verts[l]);
                    self.selection.flags[1][self.mesh.corner_edges[l] as usize]|=i32::from(self.edges[l]);
                }
            }
            let m=e.bmesh_read(self.handle)?;
            self.selection.reconcile(&m,s.mesh_mode);
            e.mesh_write_edit_selection(self.handle,&self.selection)?;
        }
        self.save_flags(e)
    }
    fn save_uv(&self,e:&mut NativeEngine)->Rna<()>{
        let vals:Vec<_>=self.coords.iter().flat_map(|p|[p.x as f32,p.y as f32]).collect();
        e.foreach_set_floats(self.handle,"uv_layers",&format!("{}.uv",self.layer),&vals)
    }
}

fn coordinates(e:&mut NativeEngine,t:&Targets,k:&Kw,weld:bool)->Rna<&'static str>{
    let rule=choice(k,"axis","ALIGN_AUTO",&["ALIGN_S","ALIGN_T","ALIGN_U","ALIGN_AUTO","ALIGN_X","ALIGN_Y"])?;
    let position=choice(k,"position_mode","MEAN",&["MEAN","MIN","MAX"])?;
    let s=Settings::read(e)?;
    let mut work=load(e,t,s)?;
    let mut lo=DVec2::splat(f64::INFINITY);
    let mut hi=DVec2::splat(f64::NEG_INFINITY);
    let mut sum=DVec2::ZERO;
    let mut n=0;
    let line=matches!(rule,"ALIGN_S"|"ALIGN_T"|"ALIGN_U") && !weld;
    let mut points=Vec::new();
    for m in &work{
        for i in m.selected_loops(s){
            let p=m.coords[i];
            lo=lo.min(p);hi=hi.max(p);sum+=p;n+=1;
            if line{points.push(p);}
        }
    }
    if n==0{return OK}
    let pivot=if weld{(lo+hi)*0.5}else{match position{"MIN"=>lo,"MAX"=>hi,_=>sum/n as f64}};
    let axis=match rule{"ALIGN_X"=>0,"ALIGN_Y"=>1,_=>usize::from(hi.x-lo.x>=hi.y-lo.y)};
    let mut ends=(DVec2::ZERO,DVec2::ZERO,0.);
    if line{
        for (i,&a) in points.iter().enumerate(){for &b in &points[i+1..]{
            let d=a.distance_squared(b);if d>ends.2{ends=(a,b,d);}
        }}
        if ends.2==0.{return OK}
    }
    let (start,end,_)=ends;
    let dir=end-start;
    for m in &mut work{
        let ids:Vec<_>=m.selected_loops(s).collect();
        if ids.is_empty(){continue}
        for l in ids{
            let p=&mut m.coords[l];
            if weld{*p=pivot;}else{match rule{
                "ALIGN_S"=>*p=start+dir*(((*p-start).dot(dir))/dir.length_squared()),
                "ALIGN_T"=>{if dir.y!=0.{p.x=start.x+dir.x*(p.y-start.y)/dir.y;}},
                "ALIGN_U"=>{if dir.x!=0.{p.y=start.y+dir.y*(p.x-start.x)/dir.x;}},
                _=>p[axis]=pivot[axis],
            }}
        }
        m.save_uv(e)?;
    }
    OK
}
fn align(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{coordinates(e,t,k,false)}
fn weld(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{coordinates(e,t,k,true)}

fn select_all(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let action=choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?;
    let s=Settings::read(e)?;
    let mut work=load(e,t,s)?;
    let on=action=="SELECT"||(action=="TOGGLE"&&!work.iter().any(|m|m.selected_loops(s).next().is_some()));
    for m in &mut work{
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            if action!="INVERT"{m.select_face(f,on);continue}
            let r=m.range(f);
            match s.mode{
                4|8=>m.select_face(f,!m.faces[f]),
                2=>{
                    for l in r.clone(){m.edges[l]=!m.edges[l];}
                    for l in r.clone(){let p=if l==r.start{r.end-1}else{l-1};m.verts[l]=m.edges[l]||m.edges[p];}
                    m.faces[f]=m.edges[r].iter().all(|&v|v);
                }
                _=>{for l in r{m.verts[l]=!m.verts[l];}},
            }
        }
        if action=="INVERT"&&s.mode==1{m.flush_vertices();}
        m.save_selection(e,s)?;
    }
    OK
}

fn hide(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let unselected=flag(k,"unselected")?;
    let s=Settings::read(e)?;
    if s.sync{
        super::mesh_edit::run_edit(e,"hide",k,t,&mut Vec::new())?;
        return OK;
    }
    for mut m in load(e,t,s)?{
        let mut keep=vec![false;m.visible.len()];
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            let hide=m.range(f).any(|l|m.selected(f,l,s)!=unselected);
            if hide{
                m.selection.flags[2][f]=0;
                m.select_face(f,false);
            }else{keep[f]=true;}
        }
        if keep!=m.visible{
            let bm=e.bmesh_read(m.handle)?;
            m.selection.flags[0].fill(0);
            m.selection.flags[1].fill(0);
            m.selection.reconcile(&bm,4);
            e.mesh_write_edit_selection(m.handle,&m.selection)?;
            m.save_flags(e)?;
        }
    }
    OK
}

fn reveal(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let on=k.get("select").map_or(Ok(true),|v|v.as_bool().ok_or_else(||ShimError::value(format!("'select={v}' expects a boolean"))))?;
    let settings=Settings::read(e)?;
    if settings.sync {
        return super::mesh_edit::run_edit(e,"reveal",k,t,&mut Vec::new());
    }
    for mut m in load(e,t,settings)? {
        let mut changed=false;
        for f in 0..m.visible.len() {
            if m.visible[f] || m.selection.hidden[2][f]!=0 {continue;}
            m.select_face(f,on);
            m.selection.flags[2][f]=1;
            for l in m.range(f) {
                m.selection.flags[0][m.mesh.corner_verts[l] as usize]=1;
                m.selection.flags[1][m.mesh.corner_edges[l] as usize]=1;
            }
            changed=true;
        }
        if changed {
            e.mesh_write_edit_selection(m.handle,&m.selection)?;
            m.save_flags(e)?;
        }
    }
    OK
}

fn mark_seam(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let s=Settings::read(e)?;
    let clear=flag(k,"clear")?;
    for m in load(e,t,s)?{
        let mut seam=flags(e,m.handle,"uv_seam",m.mesh.edges.len())?;
        let mut changed=false;
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            let r=m.range(f);
            for l in r.clone(){
                let next=if l+1==r.end{r.start}else{l+1};
                let on=match s.mode{1=>m.verts[l]&&m.verts[next],2=>m.edges[l],_=>m.faces[f]};
                if on{
                    let edge=m.mesh.corner_edges[l] as usize;
                    if seam[edge]==clear{seam[edge]=!clear;changed=true;}
                }
            }
        }
        if changed{
            if seam.iter().any(|&v|v){set_flags(e,m.handle,"uv_seam",Domain::Edge,&seam)?;}
            else{e.mesh_attribute_remove(m.handle,"uv_seam")?;}
        }
    }
    OK
}

fn select_pinned(e:&mut NativeEngine,_:&Kw,t:&Targets)->Rna<&'static str>{
    let s=Settings::read(e)?;
    if s.mode!=1{return Err(ShimError::value("Pinned vertices can be selected in Vertex Mode only"));}
    for mut m in load(e,t,s)?{
        let pinned=flags(e,m.handle,&format!(".pn.{}",m.layer),m.coords.len())?;
        for f in 0..m.visible.len() {
            if m.visible[f] {
                for l in m.range(f) {
                    m.verts[l] |= pinned[l];
                }
            }
        }
        m.flush_vertices();
        m.save_selection(e,s)?;
    }
    OK
}

fn select_winding(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let positive=choice(k,"winding","NEGATIVE",&["POSITIVE","NEGATIVE"])?=="POSITIVE";
    let extend=flag(k,"extend")?;
    select_faces(e,t,extend,|m,f|{
        let r=m.range(f);
        let p=&m.coords[r];
        let signed:f64=p.iter().zip(p.iter().cycle().skip(1)).map(|(a,b)|a.perp_dot(*b)).sum();
        if positive{signed>0.}else{signed<0.}
    })
}

fn select_tile(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let xy=location(k,"tile")?;
    if xy.x.fract()!=0.||xy.y.fract()!=0.{return Err(ShimError::value(format!("'tile={xy}' expects two integers")));}
    select_faces(e,t,flag(k,"extend")?,|m,f|{
        let uv=&m.coords[m.range(f)];
        !uv.is_empty()&&(uv.iter().sum::<DVec2>()/uv.len() as f64).floor()==xy
    })
}

fn select_faces(e:&mut NativeEngine,t:&Targets,extend:bool,select:impl Fn(&Uv,usize)->bool)->Rna<&'static str>{
    let s=Settings::read(e)?;
    for mut m in load(e,t,s)?{
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            if select(&m,f){m.select_face(f,true);}else if !extend{m.select_face(f,false);}
        }
        m.save_selection(e,s)?;
    }
    OK
}

fn select_split(e:&mut NativeEngine,_:&Kw,t:&Targets)->Rna<&'static str>{
    let s=Settings::read(e)?;
    let mut any=false;
    for mut m in load(e,t,s)?{
        let mut changed=false;
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            let r=m.range(f);
            let all=r.clone().all(|l|m.selected(f,l,s));
            if !all&&(m.verts[r.clone()].iter().any(|&v|v)||m.edges[r].iter().any(|&v|v)||m.faces[f]){
                m.select_face(f,false);changed=true;
            }
        }
        if changed{m.save_selection(e,s)?;any=true;}
    }
    if any{OK}else{CANCEL}
}

fn delimit(e:&NativeEngine,m:&Uv,k:&Kw)->Rna<Vec<bool>>{
    let mut edges=vec![false;m.mesh.edges.len()];
    let Some(raw)=k.get("delimit")else{return Ok(edges)};
    let names=raw.as_array().ok_or_else(||ShimError::value(format!("'delimit={raw}' expects an enum flag set")))?;
    for n in names{
        let attr=match n.as_str(){Some("SEAM")=>"uv_seam",Some("SHARP")=>"sharp_edge",Some("MATERIAL")=>{
            let mut material=vec![None;edges.len()];
            for f in 0..m.visible.len(){
                let id=m.mesh.material_indices.get(f).copied().unwrap_or(0);
                for l in m.range(f){let edge=m.mesh.corner_edges[l] as usize;if material[edge].replace(id).is_some_and(|old|old!=id){edges[edge]=true;}}
            }
            continue;
        },_=>return Err(ShimError::value(format!("invalid UV 'delimit={n}'")))};
        let values=flags(e,m.handle,attr,edges.len())?;
        for (hit,mark) in edges.iter_mut().zip(values){*hit|=mark;}
    }
    Ok(edges)
}

fn segment_distance(p:DVec2,a:DVec2,b:DVec2)->f64{
    let d=b-a;
    let t=if d==DVec2::ZERO{0.}else{((p-a).dot(d)/d.length_squared()).clamp(0.,1.)};
    p.distance_squared(a+d*t)
}
fn face_distance(p:DVec2,poly:&[DVec2])->f64{
    let mut inside=false;
    let mut best=f64::INFINITY;
    for (&a,&b) in poly.iter().zip(poly.iter().cycle().skip(1)){
        if (a.y>p.y)!=(b.y>p.y)&&p.x<a.x+(p.y-a.y)*(b.x-a.x)/(b.y-a.y){inside=!inside;}
        best=best.min(segment_distance(p,a,b));
    }
    if inside{0.}else{best}
}

fn select_linked(e:&mut NativeEngine,k:&Kw,t:&Targets,pick:bool)->Rna<&'static str>{
    let s=Settings::read(e)?;
    let mouse=location(k,"location")?;
    let extend=flag(k,"extend")?;
    let deselect=flag(k,"deselect")?;
    let mut work=load(e,t,s)?;
    let picked=if pick{
        work.iter().enumerate().flat_map(|(ob,m)|m.visible.iter().enumerate().filter(|(_,v)|**v).map(move|(f,_)|(face_distance(mouse,&m.coords[m.range(f)]),ob,f)))
            .min_by(|a,b|a.0.total_cmp(&b.0)).map(|(_,ob,f)|(ob,f))
    }else{None};
    if pick&&picked.is_none(){return CANCEL}
    for (ob,m) in work.iter_mut().enumerate(){
        let barriers=delimit(e,m,k)?;
        let charts=Topology::new(&m.mesh,&m.visible,&barriers).map_err(|v|ShimError::value(v.to_string()))?.charts(&m.coords);
        if pick&&!extend&&!deselect{m.deselect_visible();}
        for faces in charts{
            let hit=if pick{picked.is_some_and(|(o,f)|o==ob&&faces.contains(&f))}else{
                faces.iter().any(|&f|m.range(f).any(|l|m.selected(f,l,s)))
            };
            if hit{for f in faces{m.select_face(f,!deselect);}}
        }
        m.save_selection(e,s)?;
    }
    OK
}

fn triangles_overlap(a:&[DVec2],b:&[DVec2])->bool{
    if a.len()!=3||b.len()!=3{return false}
    let area=|p:&[DVec2]|(p[1]-p[0]).perp_dot(p[2]-p[0]).abs();
    if area(a)<=1e-12||area(b)<=1e-12{return false}
    for tri in [a,b]{
        for j in 0..3{
            let axis=(tri[(j+1)%3]-tri[j]).perp();
            let span=|q:&[DVec2]|q.iter().fold((f64::INFINITY,f64::NEG_INFINITY),|(lo,hi),p|{let d=p.dot(axis);(lo.min(d),hi.max(d))});
            let (al,ah)=span(a);let (bl,bh)=span(b);
            if ah.min(bh)<=al.max(bl)+1e-10{return false}
        }
    }
    true
}

fn select_overlap(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let s=Settings::read(e)?;
    let mut work=load(e,t,s)?;
    let extend=flag(k,"extend")?;
    let mut polys=Vec::new();
    for (ob,m) in work.iter().enumerate(){
        let seams=vec![false;m.mesh.edges.len()];
        let top=Topology::new(&m.mesh,&m.visible,&seams).map_err(|err|ShimError::value(err.to_string()))?;
        for f in top.selected_faces(){
            let uv=&m.coords[m.range(f)];
            let (lo,hi)=uv.iter().fold((DVec2::splat(f64::INFINITY),DVec2::splat(f64::NEG_INFINITY)),|(lo,hi),&p|(lo.min(p),hi.max(p)));
            polys.push((lo,hi,ob,f,top.packing_triangles(&[f],&m.coords)));
        }
    }
    polys.sort_by(|a,b|a.0.x.total_cmp(&b.0.x));
    if !extend{for m in &mut work{m.deselect_visible();}}
    for (i,(lo,hi,ob,f,tri)) in polys.iter().enumerate(){
        for (other_lo,other_hi,q,g,other) in &polys[i+1..]{
            if other_lo.x>=hi.x{break}
            if other_lo.y>=hi.y||other_hi.y<=lo.y{continue}
            if tri.iter().any(|a|other.iter().any(|b|triangles_overlap(a,b))){work[*ob].select_face(*f,true);work[*q].select_face(*g,true);}
        }
    }
    for m in &mut work{m.save_selection(e,s)?;}
    OK
}

fn uv_key(m:&Uv,l:usize)->(i32,[u64;2]){
    (m.mesh.corner_verts[l],m.coords[l].to_array().map(|v|if v==0.{0}else{v.to_bits()}))
}

fn rip(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    super::transform::unsupported(k,"mirror",json!(false))?;
    let mouse=location(k,"location")?;
    let s=Settings::read(e)?;
    if s.sync || s.mode!=1 {
        return Err(ShimError::unsupported(format!(
            "UV rip needs asynchronous vertex selection; use_uv_select_sync={}, uv_select_mode={}",
            s.sync,s.mode
        )));
    }
    let mut found=false;
    for mut m in load(e,t,s)?{
        let mut split=BTreeMap::<_,Vec<(usize,usize)>>::new();
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            for l in m.range(f){if m.selected(f,l,s){split.entry(uv_key(&m,l)).or_default().push((f,l));}}
        }
        let mut changed=false;
        for loops in split.into_values(){
            if loops.len()<=1{continue}
            if loops.len()!=2{return Err(ShimError::unsupported(format!("'location={mouse}' cannot split more than two adjacent UV face corners")));}
            let closest=loops.iter().enumerate().min_by(|(_,a),(_,b)|{
                let center=|f|{let xy=&m.coords[m.range(f)];xy.iter().sum::<DVec2>()/xy.len() as f64};
                center(a.0).distance_squared(mouse).total_cmp(&center(b.0).distance_squared(mouse))
            }).map(|(i,_)|i).unwrap();
            let (_,remove)=loops[closest];
            m.verts[remove]=false;
            changed=true;
        }
        if !changed{
            if !split_selection_exists(&m,s){continue}
            return Err(ShimError::value("Vertex must have connected vertices"));
        }
        m.save_flags(e)?;
        found=true;
    }
    if found{OK}else{CANCEL}
}

fn split_selection_exists(m:&Uv,s:Settings)->bool{m.selected_loops(s).next().is_some()}
fn rip_move(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    let empty=Kw::new();
    let nested=|key|k.get(key).map_or(Ok(&empty),|v|v.as_object().ok_or_else(||ShimError::value(format!("'{key}={v}' expects an object"))));
    let r=nested("UV_OT_rip")?;
    for (k,v) in r{if !["location","mirror","release_confirm","use_accurate"].contains(&k.as_str()){return Err(ShimError::unsupported(format!("'UV_OT_rip.{k}={v}' is not supported")));}}
    let movement=nested("TRANSFORM_OT_translate")?;
    for (k,v) in movement{if k!="value"{return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.{k}={v}' is not supported for UV rip")));}}
    if let Some(value)=movement.get("value"){
        let parsed=super::mesh_edit::json_vec(Some(value),glam::DVec3::ZERO)?;
        if parsed!=glam::DVec3::ZERO{
            return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.value={value}' requires a UV editor transform context")));
        }
    }
    rip(e,r,t)
}

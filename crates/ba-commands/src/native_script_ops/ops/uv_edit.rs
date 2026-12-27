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
        assert_eq!(clipboard::paste(&mut e,&k,&target,&mut Vec::new())?,"FINISHED");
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
    Op{id:"uv.copy_mirrored_faces",keys:&["mesh_axis","uv_axis","precision"],poll:edit_uv,run:coordinates::copy_mirrored},
    uvop!("copy", clipboard::copy),
    Op{id:"uv.paste",keys:&[],poll:edit_uv,run:clipboard::paste},
    Op{id:"uv.cursor_set",keys:&["location"],poll:cursor::set_poll,run:|e,k,t,_|cursor::set(e,k,t)},
    Op{id:"uv.snap_cursor",keys:&["target"],poll:cursor::poll,run:|e,k,t,_|cursor::snap(e,k,t)},
    uvop!("hide", hide,"unselected"),
    uvop!("reveal", reveal,"select"),
    Op{id:"uv.mark_seam",keys:&["clear"],poll:edit_uv,run:mark_seam},
    uvop!("rip", rip,"mirror","release_confirm","use_accurate","location"),
    Op{id:"uv.rip_move",keys:&["UV_OT_rip","TRANSFORM_OT_translate"],poll:edit_uv,run:rip_move},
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
pub(super) struct Settings{sync:bool,mode:u8,mesh_mode:u8}
impl Settings{
    pub(super) fn read(e:&NativeEngine)->Rna<Self>{
        let bits=setting_int(e,"uv_flag",1)?;
        let sync=bits&1!=0;
        let mesh_mode=e.mesh_select_mode()?;
        let mode=if sync{mesh_mode & mesh_mode.wrapping_neg()}else if bits&4!=0{8}else{setting_int(e,"uv_selectmode",1)?.max(1) as u8};
        Ok(Self{sync,mode,mesh_mode})
    }
}

pub(super) struct Uv{
    object:Handle,
    handle:Handle,
    mesh:Mesh,
    selection:EditSelection,
    visible:Vec<bool>,
    verts:Vec<bool>,
    edges:Vec<bool>,
    faces:Vec<bool>,
    pub(super) coords:Vec<DVec2>,
    layer:String,
}

pub(super) fn load(e:&NativeEngine,t:&Targets,s:Settings)->Rna<Vec<Uv>>{
    let mut work=Vec::new();
    for ob in edit_objects(e,t)?{
        let Some(h)=e.ptr(ob,"data")?else{continue};
        let mut mesh=e.mesh_read_columns(h)?;
        let name=e.value(h)?.string("active_uv_map_attribute");
        let Some(layer)=mesh.uv_map(name).or_else(||mesh.uv_maps.first())else{continue};
        let coords=layer.values.iter().map(|v|DVec2::new(v[0].into(),v[1].into())).collect();
        let layer=layer.name.clone();
        mesh.uvs = Default::default();
        mesh.uv_maps = Vec::new();
        mesh.float2_attributes = Vec::new();
        let selection=e.mesh_edit_selection(h)?;
        let visible=(0..mesh.face_count()).map(|i|selection.hidden[2][i]==0 && (s.sync||selection.flags[2][i]!=0)).collect();
        let n=mesh.corner_verts.len();
        let verts=if s.sync{mesh.corner_verts.iter().map(|&v|selection.flags[0][v as usize]!=0).collect()}else{flags(e,h,VERT,n)?};
        let edges=if s.sync{mesh.corner_edges.iter().map(|&v|selection.flags[1][v as usize]!=0).collect()}else{flags(e,h,EDGE,n)?};
        let faces=if s.sync{selection.flags[2].iter().map(|&n|n!=0).collect()}else{flags(e,h,FACE,mesh.face_count())?};
        work.push(Uv{object:ob,handle:h,mesh,selection,visible,verts,edges,faces,coords,layer});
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
    pub(super) fn selected_loops(&self,s:Settings)->impl Iterator<Item=usize>+'_ {
        self.visible.iter().enumerate().filter(|(_,yes)|**yes).flat_map(move|(f,_)|self.range(f).filter(move|&l|self.selected(f,l,s)))
    }
    pub(super) fn transform_mesh_handle(&self) -> Handle { self.handle }

    pub(super) fn transform_uv_target(&self) -> (Handle, &str) { (self.handle, &self.layer) }

    pub(super) fn live_transform(
        &self, e: &NativeEngine, t: &Targets, s: Settings, changed: &mut Vec<(usize, [f32; 2])>,
    ) -> Rna<()> {
        let pins = flags(e, self.handle, &format!(".pn.{}", self.layer), self.coords.len())?;
        if !pins.contains(&true) { return Ok(()); }
        let Some(ts) = e.value(t.scene(e)?)?.follow("toolsettings") else { return Ok(()); };
        let visible = self.selection.hidden[2].iter().map(|&h| h == 0).collect::<Vec<_>>();
        let seams = flags(e, self.handle, super::uv::seam_attribute(e, self.handle)?, self.mesh.edges.len())?;
        let mut selected = vec![false; self.coords.len()];
        for l in self.selected_loops(s) { selected[l] = true; }
        let mut live = super::uv::LiveUvEdit::new(e, self.object, self.handle, ts, &self.mesh,
            &visible, &seams, &pins, &selected, &self.coords, &mut Vec::new())?;
        if live.is_empty() { return Ok(()); }
        let mut uv = self.coords.clone();
        for &(l, co) in changed.iter() { uv[l] = DVec2::from_array(co.map(f64::from)); }
        live.solve(&mut uv);
        changed.clear();
        changed.extend(self.coords.iter().zip(uv).enumerate().filter_map(|(l, (&before, after))| {
            let after = after.as_vec2();
            (before.as_vec2() != after).then_some((l, after.to_array()))
        }));
        Ok(())
    }

    pub(super) fn transform_island_edges(&self, e: &NativeEngine) -> Rna<(&[i32], Vec<bool>)> {
        let attr = super::uv::seam_attribute(e, self.handle)?;
        Ok((&self.mesh.corner_edges, flags(e, self.handle, attr, self.mesh.edges.len())?))
    }

    pub(super) fn transform_island_uses_edges(&self, s: Settings) -> bool {
        if s.sync { s.mesh_mode & 2 != 0 } else { s.mode == 2 }
    }

    pub(super) fn transform_edge_selected(&self, s: Settings, corner: usize) -> bool {
        s.mode != 2 || self.edges[corner]
    }

    pub(super) fn transform_topology(&self) -> (&[i32], &[i32]) {
        (&self.mesh.face_offsets, &self.mesh.corner_verts)
    }
    pub(super) fn transform_loops(&self, s:Settings, proportional:bool) -> impl Iterator<Item=(usize,bool)> + '_ {
        self.visible.iter().enumerate().filter(|(_, yes)| **yes).flat_map(move |(f, _)| {
            self.range(f).filter_map(move |l| {
                let selected = self.selected(f, l, s);
                (proportional || selected).then_some((l, selected))
            })
        })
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
    /// Store only the named corners, keeping a transform proportional to them.
    pub(super) fn save_uv_rows(&self,e:&mut NativeEngine,corners:&[usize])->Rna<()>{
        let rows:Vec<_>=corners.iter().map(|&i|(i,self.coords[i].as_vec2().to_array())).collect();
        e.mesh_set_uv_rows(self.handle,&self.layer,&rows)
    }
    pub(super) fn save_uv(&self,e:&mut NativeEngine)->Rna<()>{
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

fn mark_seam(e:&mut NativeEngine,k:&Kw,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    let s=Settings::read(e)?;
    let clear=flag(k,"clear")?;
    let sticky=setting_int(e,"uv_sticky",0)?;
    for m in load(e,t,s)?{
        if s.sync && !m.selection.flags[1].iter().any(|&selected|selected!=0) {continue;}
        let synced=if s.sync&&sticky!=2 {
            e.image_editor_uv_sync(m.handle,&m.layer,s.mesh_mode,&m.selection.flags)
                .filter(|v|v[1].len()==m.coords.len()).map(|v|v[1].as_slice())
        }else{None};
        let seam_attr=super::uv::seam_attribute(e,m.handle)?;
        let mut seam=flags(e,m.handle,seam_attr,m.mesh.edges.len())?;
        let mut changed=Vec::new();
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            let r=m.range(f);
            for l in r.clone(){
                let next=if l+1==r.end{r.start}else{l+1};
                let on=if let Some(edges)=synced {edges[l]}
                    else if s.sync {
                        if s.mesh_mode==4&&sticky==2 {m.edges[l]}
                        else if s.mesh_mode&4!=0 {m.faces[f]}
                        else if s.mesh_mode==2 {m.edges[l]}
                        else {m.verts[l]&&m.verts[next]}
                    }else if s.mode==1 {m.verts[l]&&m.verts[next]}
                    else {m.edges[l]};
                if on{
                    let edge=m.mesh.corner_edges[l] as usize;
                    if seam[edge]==clear{seam[edge]=!clear;changed.push(edge);}
                }
            }
        }
        if !changed.is_empty(){
            if seam.iter().any(|&v|v){set_flags(e,m.handle,seam_attr,Domain::Edge,&seam)?;}
            else{e.mesh_attribute_remove(m.handle,seam_attr)?;}
            super::uv::live_unwrap(e,t,m.object,&changed,warnings)?;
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
    if s.sync && setting_int(e,"uv_sticky",0)? == 2 {
        return Err(ShimError::value("Cannot split selection with \"Sync Select\" and \"Shared Vertex\" selection enabled"));
    }
    let mut any=false;
    for mut m in load(e,t,s)?{
        if s.sync && let Some([verts, edges, faces]) = e.image_editor_uv_sync(m.handle,&m.layer,s.mesh_mode,&m.selection.flags) {
            m.verts.clone_from(verts);
            m.edges.clone_from(edges);
            m.faces.clone_from(faces);
        }
        let mut changed=false;
        for f in 0..m.visible.len(){
            if !m.visible[f]{continue}
            let r=m.range(f);
            let selection = r.clone().map(|i| (m.verts[i], m.edges[i]));
            if selection.clone().any(|(v,edge)| v||edge) && selection.into_iter().any(|(v,edge)| !v||!edge) {
                m.verts[r.clone()].fill(false);
                m.edges[r].fill(false);
                changed=true;
            }
        }
        if changed {
            if s.sync {
                e.image_editor_store_uv_sync(m.handle,m.layer,s.mesh_mode,m.selection.flags,[m.verts,m.edges,m.faces]);
            } else { m.save_flags(e)?; }
            any=true;
        }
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


fn select_linked(e:&mut NativeEngine,k:&Kw,t:&Targets,pick:bool)->Rna<&'static str>{
    let s=Settings::read(e)?;
    let mut mouse=location(k,"location")?;
    let mut scale=DVec2::ONE;
    if pick && t.region.is_some() {
        let Ok((x,y))=super::uv_image::axes(e,t) else {return CANCEL;};
        if t.invoked() {
            let Some(p)=super::uv_image::event_position(t)? else {return CANCEL;};
            mouse=DVec2::new(x.view(p[0]).into(),y.view(p[1]).into());
        }
        scale=DVec2::new((x.pixel(1.)-x.pixel(0.)).abs().into(),(y.pixel(1.)-y.pixel(0.)).abs().into());
    }
    let extend=flag(k,"extend")?;
    let deselect=flag(k,"deselect")?;
    let mut work=load(e,t,s)?;
    let mut best=None;
    if pick {
        for (object,m) in work.iter().enumerate() {
            for (face,_) in m.visible.iter().enumerate().filter(|(_,visible)|**visible) {
                let poly=&m.coords[m.range(face)];
                for (&a,&b) in poly.iter().zip(poly.iter().cycle().skip(1)) {
                    let d=b-a;
                    let weight=if d==DVec2::ZERO {0.} else {((mouse-a).dot(d)/d.length_squared()).clamp(0.,1.)};
                    let distance=((a+d*weight-mouse)*scale).length_squared();
                    if best.is_none_or(|(min,_,_)|distance<min) { best=Some((distance,object,face)); }
                }
            }
        }
    }
    let picked=best.map(|(_,ob,face)|(ob,face));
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

fn rip(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str>{
    super::uv_image::rip(e,t,location(k,"location")?.as_vec2(),None)
}
fn rip_move(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str>{
    let empty=Kw::new();
    let nested=|key|k.get(key).map_or(Ok(&empty),|v|v.as_object().ok_or_else(||ShimError::rna_type(format!("'{key}={v}' expects an object"))));
    let validate=|name:&str,keys:&[&str],props:&Kw|{
        if let Some(key)=props.keys().find(|key|!keys.contains(&key.as_str())){
            return Err(ShimError::rna_type(format!("'{name}': unexpected keyword argument '{key}'")));
        }
        Ok(())
    };
    let r=nested("UV_OT_rip")?;
    validate("UV_OT_rip",&["location","mirror","release_confirm","use_accurate"],r)?;
    let translate=super::transform::OPS.iter().find(|op|op.id=="transform.translate").unwrap();
    let mut movement=nested("TRANSFORM_OT_translate")?.clone();
    validate("TRANSFORM_OT_translate",translate.keys,&movement)?;
    movement.entry("mirror").or_insert(Value::Bool(false));
    movement.entry("use_proportional_edit").or_insert(Value::Bool(false));
    let status=super::uv_image::rip(e,t,location(r,"location")?.as_vec2(),Some(reports))?;
    if status!="FINISHED" {return Ok(status);}
    (translate.run)(e,&movement,t,reports)
}

use crate::editor::{Cx,Editor,Space};
use crate::timeline::*;
use base64::{Engine,engine::general_purpose::STANDARD};
use egui::{Align2,Color32,FontId,PointerButton,Pos2,Rect,Stroke,StrokeKind,Ui,Vec2,pos2,vec2};
use serde_json::{Value,json};

const CHANNEL: f32 = 160.;
const SIDEBAR: f32 = 280.;
const FOOTAGE:&str=r#"
return C.window.screen.areas[params.area].spaces.active.studio_clip_pixels(C.scene.frame_current,params.width,params.height);
"#;
const QUERY: &str = r#"
const a=C.window.screen.areas[params.area],s=a.spaces.active,c=s.clip,t=c?.tracking;
const arr=v=>Array.from(v??[]), n=o=>Array.from(o??[]);
const o=t?.objects?.active, input=C.preferences?.inputs;
const rec=o?.reconstruction??t?.reconstruction, graph=s.view==='GRAPH';
const errors=graph&&s.show_graph_tracks_error
    ? c?.['studio_graph_errors'+(s.show_graph_only_selected?'_selected':'')+(s.show_graph_hidden?'_hidden':'')] : null;
const tracks=arr(o?.tracks ?? t?.tracks).map((r,i)=>({
    name:r.name,path:(o?'tracking.objects.active.tracks':'tracking.tracks')+'['+i+']',
    hide:r.hide,lock:r.lock,selected:r.select??r.select_anchor,active:r===(o?.tracks?.active??t?.tracks?.active),
    average_error:r.average_error,offset:n(r.offset),
    markers:arr(r.markers).map((m,j)=>[m.frame,n(m.co),m.mute,m.is_keyed,n(m.pattern_corners).map(n),n(m.search_min),n(m.search_max),errors?.[i]?.[j]]),
}));
const planes=arr(o?.plane_tracks??t?.plane_tracks).map(p=>[p.select,arr(p.markers).map(m=>[m.frame,n(m.corners).map(n),m.mute])]);
const d=t?.dopesheet, masking=s.mode==='MASK', mask=masking?s.mask:null;
return {path:c?.filepath ? bpy.path.abspath(c.filepath) : '',length:c?.frame_duration,start:c?.frame_start,
    size:n(c?.size),tracks,planes,
    lens:c?.studio_clip_lens,stable:s.show_stable,undistort:s.clip_user?.use_render_undistorted,mute:s.use_mute_footage,
    aperture:s.studio_clip_aperture,region:arr(a.regions).find(r=>r.type==='WINDOW')?.studio_region_size,
    navigate:C.preferences?.view?.show_navigate_ui!==false&&s.show_gizmo!==false&&s.show_gizmo_navigate!==false,
    mask:mask?.name,cursor:s.studio_clip_cursor,solver:[o?.keyframe_a,o?.keyframe_b],
    filtered:c?.use_proxy===true && !['FULL','PROXY_100'].includes(s.clip_user?.proxy_render_size),
    zoom_drag:[input?.view_zoom_method==='SCALE',input?.view_zoom_axis==='HORIZONTAL',input?.invert_mouse_zoom],
    splines:mask?.studio_mask_splines,
    frame_errors:graph&&s.show_graph_frames ? arr(rec?.cameras).map(c=>[c.frame,c.average_error]) : [],
    graph:[s.show_graph_tracks_motion,s.show_graph_tracks_error,s.show_graph_frames,s.show_graph_only_selected,s.show_graph_hidden],
    graph_view:graph,dope_view:s.view==='DOPESHEET',
    display:[s.show_marker_pattern,s.show_marker_search,s.show_names,s.show_disabled,s.show_track_path,s.lock_selection],
    dope:[d?.show_only_selected,d?.show_hidden,d?.sort_method,d?.use_invert_sort]};
"#;

struct Point {
    frame:f32, xy:[f32;2], mute:bool, keyed:bool,
    pattern:Vec<[f32;2]>, search:Option<[[f32;2];2]>,error:Option<f32>,
}

struct Track {name:String,path:String,hide:bool,lock:bool,selected:bool,active:bool,error:f32,points:Vec<Point>,offset:[f32;2],span:[i32;4]}

#[derive(Clone,Copy)]
struct Motion { a:[f32;2],b:[f32;2],curve:usize,track:Option<usize> }

struct Plane { selected:bool, markers:Vec<(f32,[[f32;2];4],bool)> }

impl Plane {
    /// Blender shows the marker at the current frame, otherwise the previous one.
    fn marker(&self,frame:f32)->Option<&(f32,[[f32;2];4],bool)> {
        self.markers.iter().rev().find(|m|m.0<=frame).or(self.markers.first())
    }
}

struct MaskKnot { points:[[f32;2];3],selected:[bool;3],weight:f32,feather:Vec<(f32,f32,bool)> }
struct MaskSpline {cyclic:bool,knots:Vec<MaskKnot>,smooth:bool}

fn clip_pixel(rect:Rect,[x,y]:[f32;2])->Pos2 {
    pos2(rect.left()+x*rect.width(),rect.bottom()-y*rect.height())
}

fn feather_point(a:&MaskKnot,b:&MaskKnot,t:f32,weight:f32)->([f32;2],glam::Vec2) {
    let [p,q,r,s]=[a.points[1],a.points[2],b.points[0],b.points[1]].map(glam::Vec2::from_array);
    let u=1.-t;
    let position=p*u.powi(3)+q*(3.*u*u*t)+r*(3.*u*t*t)+s*t.powi(3);
    let normal=((q-p)*u*u+(r-q)*2.*u*t+(s-r)*t*t).perp().normalize_or_zero();
    ((position+normal*weight).to_array(),normal)
}

fn feather_at(a:&MaskKnot,b:&MaskKnot,t:f32,multiplier:f32)->([f32;2],glam::Vec2) {
    feather_point(a,b,t,(a.weight*(1.-t)+b.weight*t)*multiplier)
}

#[derive(Default)]
struct Movie {
    path:String,size:[f32;2],start:f32,length:f32,
    tracks:Vec<Track>,graph:Vec<Motion>,index:Spatial,visible:Vec<usize>,
    graph_flags:[bool;5],display:[bool;6],dope:[bool;3],sort:String,
    aperture:Option<(f32,[f32;2])>,aspect:[f32;2],region:[f32;2],
    mask:String,splines:Vec<MaskSpline>,planes:Vec<Plane>, cursor:Option<[f32;2]>, solver:Option<[f32;2]>, filtered:bool,
    lens:Option<Lens>,stable:bool,undistort:bool,mute:bool,navigate:bool,zoom_drag:[bool;3],
}

impl Movie {
    fn segment(&mut self,bounds:&mut Vec<(usize,Bounds)>,a:[f32;2],b:[f32;2],curve:usize,track:Option<usize>) {
        bounds.push((self.graph.len(),Bounds{x:[a[0],b[0]],y:[a[1].min(b[1]),a[1].max(b[1])]}));
        self.graph.push(Motion{a,b,curve,track});
    }

    fn parse(v:&Value)->Self {
        let start=v["start"].as_f64().unwrap_or(1.) as f32;
        let mut m=Self{path:text(v,"path").into(),size:pair(&v["size"]).unwrap_or([0.;2]),
            start,length:num(v,"length"),
            graph_flags:std::array::from_fn(|i|v["graph"][i].as_bool().unwrap_or(i==0)),
            display:std::array::from_fn(|i|v["display"][i].as_bool().unwrap_or(i==0||i==3)),
            dope:[v["dope"][0].as_bool().unwrap_or(false),v["dope"][1].as_bool().unwrap_or(false),v["dope"][3].as_bool().unwrap_or(false)],
            sort:v["dope"][2].as_str().unwrap_or("NAME").into(),
            aspect:pair(&v["aperture"][2]).unwrap_or([1.;2]),
            mask:text(v,"mask").into(),cursor:pair(&v["cursor"]),solver:pair(&v["solver"]),filtered:yes(v,"filtered"),
            lens:Lens::parse(&v["lens"]),stable:yes(v,"stable"),undistort:yes(v,"undistort"),mute:yes(v,"mute"),
            navigate:v["navigate"].as_bool().unwrap_or(true),
            zoom_drag:std::array::from_fn(|i|v["zoom_drag"][i].as_bool().unwrap_or(false)),
            splines:items(&v["splines"]).map(|s|MaskSpline {
                cyclic:s[0].as_bool().unwrap_or(false),smooth:s[2].as_bool().unwrap_or(false),
                knots:items(&s[1]).filter_map(|v|Some(MaskKnot {
                    points:[pair(&v[0][0])?,pair(&v[0][1])?,pair(&v[0][2])?],
                    selected:std::array::from_fn(|i|v[1][i].as_bool().unwrap_or(false)),
                    weight:v[2].as_f64().unwrap_or_default() as f32,
                    feather:items(&v[3]).filter_map(|u|serde::Deserialize::deserialize(u).ok()).collect(),
                })).collect(),
            }).collect(),
            planes:items(&v["planes"]).map(|p|{
                let mut markers:Vec<_>=items(&p[1]).filter_map(|m|Some((m[0].as_f64()? as f32+start-1.,
                    [pair(&m[1][0])?,pair(&m[1][1])?,pair(&m[1][2])?,pair(&m[1][3])?],m[2].as_bool().unwrap_or(false)))).collect();
                markers.sort_unstable_by(|a,b|a.0.total_cmp(&b.0));
                Plane{selected:p[0].as_bool().unwrap_or(false),markers}
            }).collect(),
            aperture:v["aperture"][0][0].as_f64().map(|v|v as f32).filter(|v|v.is_finite()&&*v>0.)
                .zip(pair(&v["aperture"][1])),region:pair(&v["region"][0]).unwrap_or([0.;2]),..Self::default()};
        let mut motion_bounds=Vec::new();
        for (i,track) in items(&v["tracks"]).enumerate() {
            let mut points:Vec<_>=items(&track["markers"]).filter_map(|p|Some(Point{frame:p[0].as_f64()? as f32+start-1.,xy:pair(&p[1])?,
                mute:p[2].as_bool().unwrap_or(false),keyed:p[3].as_bool().unwrap_or(false),pattern:items(&p[4]).filter_map(pair).collect(),
                search:pair(&p[5]).zip(pair(&p[6])).map(|(a,b)|[a,b]),error:p[7].as_f64().map(|v|v as f32),})).collect();
            points.sort_unstable_by(|a,b|a.frame.total_cmp(&b.frame));
            let (mut first,mut last,mut total,mut longest,mut run)=(i32::MAX,i32::MIN,0,0,0);
            for p in &points {
                if p.mute {run=0;continue;}
                let frame=p.frame as i32;
                if last.checked_add(1)!=Some(frame) {run=0;}
                run+=1;longest=longest.max(run);total+=1;first=first.min(frame);last=frame;
            }
            let track=Track{name:text(track,"name").into(),path:text(track,"path").into(),hide:yes(track,"hide"),lock:yes(track,"lock"),
                selected:yes(track,"selected"),active:yes(track,"active"),error:num(track,"average_error"),points,
                offset:pair(&track["offset"]).unwrap_or([0.;2]),span:[longest,total,first,last]};
            if yes(v,"dope_view")&&!(m.dope[0]&&!track.selected || track.hide&&!m.dope[1]){m.visible.push(i);}
            if yes(v,"graph_view")&&m.graph_flags[0]&&(!m.graph_flags[3]||track.selected)&&(!track.hide||m.graph_flags[4]){
                let mut previous:Option<(&Point,[f32;2])>=None;
                for marker in &track.points {
                    if marker.mute {previous=None;continue;}
                    if let Some((last,old))=previous {
                        let d=(marker.frame-last.frame).max(1.);
                        let speed=std::array::from_fn(|j|(marker.xy[j]-last.xy[j])*m.size[j]/d);
                        for j in 0..2{
                            let a=[last.frame,old[j]];let b=[marker.frame,speed[j]];
                            m.segment(&mut motion_bounds,a,b,j,Some(i));
                        }
                        previous=Some((marker,speed));
                    }else{previous=Some((marker,[0.;2]));}
                }
            }
            if m.graph_flags[1] {
                let mut previous=None;
                for marker in &track.points {
                    let p=marker.error.map(|e|[marker.frame,e]);
                    if let Some(b)=p {
                        m.segment(&mut motion_bounds,previous.unwrap_or(b),b,2,Some(i));
                    }
                    previous=p;
                }
            }
            m.tracks.push(track);
        }
        let mut previous:Option<[f32;2]>=None;
        for [frame,error] in items(&v["frame_errors"]).filter_map(pair) {
            let b=[frame+start-1.,error];
            if let Some(a)=previous.filter(|a|b[0]-a[0]==1.) {
                m.segment(&mut motion_bounds,a,b,3,None);
            }
            previous=Some(b);
        }
        m.visible.sort_by(|&a,&b|{
            let a=&m.tracks[a];let b=&m.tracks[b];
            let order=match m.sort.as_str(){"LONGEST"=>a.span[0].cmp(&b.span[0]),"TOTAL"=>a.span[1].cmp(&b.span[1]),
                "AVERAGE_ERROR"=>a.error.total_cmp(&b.error),"START"=>a.span[2].cmp(&b.span[2]),
                "END"=>a.span[3].cmp(&b.span[3]),_=>a.name.cmp(&b.name)};
            if m.dope[2]{order.reverse()}else{order}
        });
        m.index=Spatial::new(motion_bounds);
        m
    }
}

#[derive(Clone,Copy)]
enum MarkerHandle { Corner(usize), Search }
type MarkerDrag=(usize,MarkerHandle,Pos2,Pos2);

pub struct Clip {
    space:Space,area:Option<usize>,meta:Meta,meta_rev:Option<u64>,movie:Movie,movie_rev:Option<u64>,
    view:View,frame_texture:Option<egui::TextureHandle>,frame_rev:Option<u64>,frame_error:Option<String>,
    error:Option<String>,drag:Option<Pos2>,pan:Option<Pos2>,lasso:Vec<Pos2>,
    marker_drag:Option<MarkerDrag>,feather_drag:Option<(Pos2,[f32;2],glam::Vec2)>,
    insertion:Option<(Pos2,bool)>,plane_drag:Option<Pos2>,curve_drag:Option<Pos2>,
    navigation:Navigation,cache_frame:Option<f32>,sidebar_tab:String,
}

impl Clip {
    pub fn new(space:Space)->Self {
        Self{space,area:None,meta:Meta::default(),meta_rev:None,movie:Movie::default(),movie_rev:None,view:View::default(),
            frame_texture:None,frame_rev:None,frame_error:None,error:None,
            drag:None,pan:None,lasso:Vec::new(),marker_drag:None,feather_drag:None,insertion:None,plane_drag:None,curve_drag:None,
            navigation:Navigation::default(),cache_frame:None,sidebar_tab:String::new()}
    }

    fn refresh(&mut self,cx:&mut Cx<'_>){
        if self.area!=Some(cx.area){
            self.area=Some(cx.area);self.view=View::default();self.meta_rev=None;self.movie_rev=None;
            self.drag=None;self.pan=None;self.marker_drag=None;self.feather_drag=None;self.lasso.clear();self.insertion=None;
            self.plane_drag=None;self.curve_drag=None;self.navigation=Navigation::default();self.cache_frame=None;self.sidebar_tab.clear();
            self.frame_texture=None;self.frame_rev=None;self.frame_error=None;
        }
        self.error=self.meta.read(cx.client,cx.area,&mut self.meta_rev);
        if self.movie_rev==Some(cx.client.revision()) || self.meta.mode!="MASK"&&self.meta.playing&&self.movie_rev.is_some(){return;}
        let key=format!("timeline/clip/tracking/{}",cx.area);
        match cx.client.query_versioned(&key,QUERY,json!({"area":cx.area})) {
            Some((r,Ok(v))) if Some(r)!=self.movie_rev=>{
                self.movie=Movie::parse(v);self.movie_rev=Some(r);
                if self.meta.view=="GRAPH" && self.view.y.is_none(){self.view.y=Some([-10.,10.]);}
            }
            Some((_,Err(e)))=>self.error=Some(e.clone()),_=>{}
        }
    }

    fn owner(&self)->String {format!("C.window.screen.areas[{}].spaces.active.clip",self.area.unwrap_or(0))}

    fn region_pixel(&self,rect:Rect,at:Pos2)->[f32;2] {
        let delta=at-rect.center();
        let extent=Vec2::from(self.movie.region);
        let extent=if extent.x>0.&&extent.y>0.{extent}else{rect.size()};
        [extent.x*0.5+delta.x,extent.y*0.5-delta.y]
    }

    fn footage(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,rect:Rect) {
        let p=ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        p.rect_filled(rect, 0., Color32::from_gray(48));
        let r=ui.interact(rect,ui.id().with("clip-footage"),egui::Sense::click_and_drag());
        let (mods,cancel,origin,pinch)=ui.input(|i|(i.modifiers,i.key_pressed(egui::Key::Escape),i.pointer.press_origin(),
            i.zoom_delta()));
        let mask=self.meta.mode=="MASK";
        if mods.is_none(){r.clone().context_menu(|ui|entries(ui,cx,"CLIP_MT_tracking_context_menu","WINDOW"));}
        if cancel{self.drag=None;self.pan=None;self.marker_drag=None;self.feather_drag=None;self.lasso.clear();self.insertion=None;
            self.plane_drag=None;self.curve_drag=None;}
        if !cancel&&mods.ctrl&&mods.alt&&r.drag_started_by(PointerButton::Secondary)&&let Some(at)=origin{
            self.lasso.clear();self.lasso.push(at);
        }
        if !self.lasso.is_empty(){
            if let Some(at)=r.interact_pointer_pos()&&self.lasso.last()!=Some(&at){self.lasso.push(at);}
            if r.drag_stopped_by(PointerButton::Secondary){
                if self.lasso.len()>=3{
                    let path=self.lasso.iter().map(|&at|json!({"loc":self.region_pixel(rect,at)})).collect::<Vec<_>>();
                    op(cx,if mask{"mask.select_lasso"}else{"clip.select_lasso"},
                        json!({"path":path,"mode":if mods.shift{"SUB"}else{"ADD"}}),"WINDOW");
                }
                self.lasso.clear();
            }else{
                for line in self.lasso.windows(2){p.line_segment([line[0],line[1]],Stroke::new(1.,PLAYHEAD));}
            }
        }
        if r.drag_started_by(PointerButton::Middle){self.pan=origin;}
        let shift=self.pan.zip(r.interact_pointer_pos()).map_or(Vec2::ZERO,|(a,b)|b-a);
        let (nav_shift, nav_scale)=self.navigation.delta(ui).map_or((Vec2::ZERO,1.),|(zoom,delta)|{
            if zoom {(Vec2::ZERO,nav_zoom(delta,self.movie.zoom_drag))}else{(delta,1.)}
        });
        let make_image=|size:[f32;2]|{
            let [ax,ay]=self.movie.aspect.map(|x|x.max(f32::EPSILON));
            let pixels=vec2(size[0]*ax/ax.min(ay),size[1]*ay/ax.min(ay));
            let fit=(rect.width()/pixels.x.max(1.)).min(rect.height()/pixels.y.max(1.));
            let (scale,offset)=self.movie.aperture.unwrap_or((fit,[0.;2]));
            let scale=scale.max(f32::EPSILON)*nav_scale;
            let extent=pixels*scale;
            let density=ui.ctx().pixels_per_point();
            let region=(rect.size()*density).round();
            let offset=(region-extent*density)*0.5-vec2(offset[0],offset[1])*scale*density;
            let origin=vec2(offset.x.trunc(),offset.y.trunc())/density;
            let lower_left=pos2(rect.left(),rect.bottom()-1./density)+vec2(origin.x,-origin.y)+shift+nav_shift;
            Rect::from_min_size(lower_left-vec2(0.,extent.y),extent)
        };
        let [w,h]=self.movie.size;
        let mut image=make_image(if w>0.&&h>0.{[w,h]}else{[256.,256.]});
        if self.movie.path.is_empty() || self.movie.mute {
            empty_grid(&p,image,self.movie.aperture.map_or(1.,|v|v.0)*nav_scale);
        }
        let mut status=None;
        let matrix=self.meta.clip_stabilization;
        let lens=self.movie.lens.filter(|_|self.movie.undistort);
        let stabilized=|pos:[f32;2]|matrix.transform_point3(glam::Vec2::from_array(pos).extend(0.)).truncate().to_array();
        if !self.movie.path.is_empty() && !self.movie.mute {
            if self.frame_rev!=Some(cx.client.revision()) {
                let key=format!("timeline/clip/frame/{}",cx.area);
                let size=[rect.width(),rect.height()].map(|v|(v*ui.ctx().pixels_per_point()).round().max(1.) as usize);
                if let Some((rev,result))=cx.client.query_versioned(&key,FOOTAGE,json!({
                    "area":cx.area,"width":size[0],"height":size[1]}))
                    && self.frame_rev!=Some(rev)
                {
                    self.frame_rev=Some(rev);
                    let image=result.as_ref().map_err(String::clone).and_then(|v|{
                        let size=[v[0].as_u64().unwrap_or_default() as usize,v[1].as_u64().unwrap_or_default() as usize];
                        let rgba=STANDARD.decode(v[2].as_str().unwrap_or("")).map_err(|e|e.to_string())?;
                        if size.contains(&0)||size[0].checked_mul(size[1]).and_then(|n|n.checked_mul(4))!=Some(rgba.len()){
                            return Err("Invalid Clip preview raster".into());
                        }
                        Ok(egui::ColorImage::from_rgba_unmultiplied(size,&rgba))
                    });
                    match image {
                        Ok(pixels)=>{
                            self.frame_error=None;
                            let sampling=if self.movie.filtered {egui::TextureOptions::LINEAR} else {egui::TextureOptions::NEAREST};
                            if let Some(t)=&mut self.frame_texture{t.set(pixels,sampling);}
                            else{self.frame_texture=Some(ui.ctx().load_texture("clip-preview",pixels,sampling));}
                        }
                        Err(error)=>{self.frame_error=Some(error);self.frame_texture=None;}
                    }
                }
            }
            match (&self.frame_texture,&self.frame_error){
                (Some(texture),_)=>{
                    if w<=0.||h<=0.{let [w,h]=texture.size();image=make_image([w as f32,h as f32]);}
                    if matrix==glam::Mat4::IDENTITY {
                        p.image(texture.id(),image,Rect::from_min_max(Pos2::ZERO,pos2(1.,1.)),Color32::WHITE);
                    }else{
                        let mut mesh=egui::Mesh::with_texture(texture.id());
                        for [u,v] in [[0.,0.],[1.,0.],[1.,1.],[0.,1.]] {
                            let [x,y]=stabilized([u,1.-v]);
                            mesh.vertices.push(egui::epaint::Vertex{pos:clip_pixel(image,[x,y]),uv:pos2(u,v),color:Color32::WHITE});
                        }
                        mesh.add_triangle(0,1,2);mesh.add_triangle(0,2,3);p.add(egui::Shape::mesh(mesh));
                    }
                }
                (None,None)=>{}
                (None,Some(e))=>{status=Some(e.to_owned());}
            }
        }
        if let Some(msg)=status {
            p.text(rect.center(),Align2::CENTER_CENTER,msg,FontId::proportional(13.),ui.visuals().weak_text_color());
        }
        let tr=|pos|clip_pixel(image,stabilized(lens.map_or(pos,|l|l.map(pos,true))));
        let inverse=matrix.inverse();
        let clip_at=|p:Pos2|{
            let pt=glam::Vec3::new((p.x-image.left())/image.width().max(1.),(image.bottom()-p.y)/image.height().max(1.),0.);
            let pt=inverse.transform_point3(pt).truncate().to_array();
            lens.map_or(pt,|l|l.map(pt,false))
        };
        if !self.movie.path.is_empty() {
            if r.hovered(){
                // Wheel input reaches the clip operators through the keymap; pinch is direct.
                if pinch!=1.{op(cx,"clip.view_zoom",json!({"factor":pinch}),"WINDOW");}
            }
            if r.drag_stopped_by(PointerButton::Middle)&&self.pan.take().is_some()&&shift!=egui::Vec2::ZERO {
                let zoom=self.movie.aperture.map_or(image.width()/w.max(1.),|v|v.0).max(f32::EPSILON);
                op(cx,"clip.view_pan",json!({"offset":[-shift.x/zoom,shift.y/zoom]}),"WINDOW");
            }
        }
        if !cancel&&mods.ctrl&&!mods.alt&&r.drag_started_by(PointerButton::Primary)&&let Some(at)=origin.filter(|at|image.contains(*at)){
            self.insertion=Some((at,mods.shift));
        }
        if let Some(cursor)=self.movie.cursor {
            draw_cursor(&p,clip_pixel(image,stabilized(cursor)));
        }
        if mask {
            self.mask_overlay(ui,cx,&p,image,&r);
            return;
        }
        if let Some((start,_))=self.insertion {
            if let Some(at)=r.interact_pointer_pos(){
                p.circle_stroke(at,5.,Stroke::new(1.,SELECTED));
                if r.drag_stopped_by(PointerButton::Primary){
                    self.insertion=None;
                    let a=clip_at(start);let b=clip_at(at);
                    op(cx,"clip.add_marker_slide",json!({"CLIP_OT_add_marker":{"location":a},
                        "TRANSFORM_OT_translate":{"value":[b[0]-a[0],b[1]-a[1],0.]}}),"WINDOW");
                }
            }
        }
        if mods.shift&&!mods.ctrl&&!mods.alt&&r.hovered()
            &&let Some(at)=ui.input(|i|if i.pointer.button_pressed(PointerButton::Secondary){i.pointer.hover_pos()}else{None})
        {
            op(cx,"clip.cursor_set",json!({"location":clip_at(at)}),"WINDOW");
        }
        if let Some(at)=r.interact_pointer_pos().filter(|&p|image.contains(p)){
            let co=clip_at(at);
            if r.clicked_by(PointerButton::Primary){
                if mods.ctrl{op(cx,"clip.add_marker_slide",json!({"CLIP_OT_add_marker":{"location":co}}),"WINDOW");}
                else{invoke(cx,"clip.select",json!({"location":co,"extend":mods.shift,"deselect_all":!mods.shift}),"WINDOW",
                    json!({"event":{"ui_scale":1.}}));}
            }
        }
        let current=self.meta.frame.round();
        let marker=|track:&Track|track.points.binary_search_by(|p|p.frame.total_cmp(&current)).ok();
        if self.insertion.is_none()&&r.drag_started_by(PointerButton::Primary)&&let Some(o)=origin {
            let mut closest=8.;
            for (i,t) in self.movie.tracks.iter().enumerate().filter(|(_,t)|t.selected&&!t.lock&&!t.hide) {
                let Some(m)=marker(t).map(|j|&t.points[j]).filter(|m|!m.mute) else{continue;};
                let mut pick=|[x,y]:[f32;2],handle|{
                    let pos=tr([m.xy[0]+x,m.xy[1]+y]);
                    let d=pos.distance(o);
                    if d<closest {closest=d;self.marker_drag=Some((i,handle,pos,o));}
                };
                if self.movie.display[0]{for (j,&xy) in m.pattern.iter().enumerate(){pick(xy,MarkerHandle::Corner(j));}}
                if self.movie.display[1]&&let Some([a,b])=m.search{pick([a[0],0.5*(a[1]+b[1])],MarkerHandle::Search);}
            }
            if self.marker_drag.is_none()&&self.movie.planes.iter().filter(|p|p.selected)
                .filter_map(|p|p.marker(current)).any(|m|m.1.iter().any(|&c|tr(c).distance(o)<12.))
            {
                self.plane_drag=Some(o);
            }
            if self.marker_drag.is_none()&&self.plane_drag.is_none()&&self.movie.tracks.iter().any(|t|
                t.selected&&!t.lock&&!t.hide&&marker(t).is_some_and(|i|{
                    let [x,y]=t.points[i].xy;tr([x+t.offset[0],y+t.offset[1]]).distance(o)<11.
                })){
                self.drag=Some(o);
            }
        }
        let normalized=|a:Pos2,b:Pos2|{
            let [x,y]=clip_at(a);let [u,v]=clip_at(b);[u-x,v-y]
        };
        let delta=self.drag.zip(r.interact_pointer_pos()).map(|(a,b)|normalized(a,b)).unwrap_or_default();
        let slide=self.marker_drag.zip(r.interact_pointer_pos())
            .map(|((i,k,_,a),b)|(i,k,normalized(a,b)));
        for (track,t) in self.movie.tracks.iter().enumerate() {
            if t.hide{continue;}
            let Some(i)=marker(t)else{continue;};let m=&t.points[i];
            if m.mute&&!self.movie.display[3]{continue;}
            let color=if t.active {SELECTED}else if t.selected {Color32::from_rgb(113,215,132)}else{Color32::from_rgb(139,197,109)};
            let color=if m.mute {color.gamma_multiply(0.45)}else{color};
            let xy=if t.selected&&!t.lock{[m.xy[0]+delta[0],m.xy[1]+delta[1]]}else{m.xy};
            let center=tr([xy[0]+t.offset[0],xy[1]+t.offset[1]]);
            if !image.expand(10.).contains(center){continue;}
            let radius=if m.keyed{4.}else{3.};
            let stroke=Stroke::new(1.,color);
            p.rect_stroke(Rect::from_center_size(center,vec2(radius*2.,radius*2.)),1.,stroke,StrokeKind::Inside);
            if self.movie.display[0]&&m.pattern.len()>=3{
                let mut points:Vec<_>=m.pattern.iter().enumerate().map(|(j,&[x,y])|{
                    let [dx,dy]=slide.filter(|(i,k,_)|*i==track&&matches!(k,MarkerHandle::Corner(k) if *k==j))
                        .map_or([0.;2],|(_,_,d)|d);
                    tr([xy[0]+x+dx,xy[1]+y+dy])
                }).collect();
                if t.selected&&!t.lock {for &at in &points {p.circle_filled(at,2.5,color);}}
                points.push(points[0]);p.add(egui::Shape::line(points,stroke));
            }
            if self.movie.display[1]&&let Some([a,b])=m.search{
                let [dx,dy]=slide.filter(|(i,k,_)|*i==track&&matches!(k,MarkerHandle::Search)).map_or([0.;2],|(_,_,d)|d);
                let rect=Rect::from_two_pos(tr([xy[0]+a[0]+dx,xy[1]+a[1]+dy]),tr([xy[0]+b[0]+dx,xy[1]+b[1]+dy]));
                p.rect_stroke(rect,0.,stroke,StrokeKind::Inside);
                if t.selected&&!t.lock{p.circle_filled(pos2(rect.left(),rect.center().y),2.5,color);}
            }
            if self.movie.display[4]&&t.selected{
                let frames=t.points.iter().take(i+1).rev().take_while(|m|!m.mute&&current-m.frame<=20.).map(|m|tr(m.xy)).collect::<Vec<_>>();
                if frames.len()>1{p.add(egui::Shape::line(frames,Stroke::new(1.,color.gamma_multiply(0.65))));}
            }
            if self.movie.display[2]{p.text(center+vec2(6.,-6.),Align2::LEFT_BOTTOM,&t.name,FontId::proportional(11.),color);}
        }
        let plane_moved=self.plane_drag.zip(r.interact_pointer_pos());
        for plane in &self.movie.planes {
            let Some(&(_,corners,mute))=plane.marker(current)else{continue;};
            if mute&&!self.movie.display[3]{continue;}
            let mut points=corners.map(tr);
            if plane.selected&&let Some((start,end))=plane_moved
                && let Some(corner)=points.iter_mut().find(|p|p.distance(start)<12.)
            {
                *corner+=end-start;
            }
            let color=if plane.selected{SELECTED}else{Color32::from_rgb(139,197,109)};
            let color=if mute{color.gamma_multiply(0.45)}else{color};
            for i in 0..4 {p.line_segment([points[i],points[(i+1)%4]],Stroke::new(1.,color));}
            if plane.selected {for at in points {p.circle_filled(at,3.,color);}}
        }
        if r.drag_stopped_by(PointerButton::Primary) {
            if let Some(start)=self.plane_drag.take()&&let Some(end)=r.interact_pointer_pos()&&end!=start {
                let [x,y]=self.region_pixel(rect,start);
                let [ex,ey]=self.region_pixel(rect,end);
                invoke(cx,"clip.slide_plane_marker",json!({}),"WINDOW",
                    json!({"event":{"mouse_region_x":x,"mouse_region_y":y,"end_mouse_region_x":ex,"end_mouse_region_y":ey}}));
            }
            if let Some((_,_,start,_))=self.marker_drag.take()
                && let Some((_,_,d))=slide.filter(|(_,_,d)|*d!=[0.;2])
                && self.movie.region.iter().all(|v|*v>0.)
            {
                let [w,h]=self.movie.region;
                let pixel=[(w*0.5+start.x-rect.center().x).round() as i32,(h*0.5+rect.center().y-start.y).round() as i32];
                invoke(cx,"clip.slide_marker",json!({"offset":d}),"WINDOW",event(pixel,mods));
            }
            if self.drag.take().is_some()&&delta!=[0.;2] {
                op(cx,"transform.translate",json!({"value":[delta[0],delta[1],0.]}),"WINDOW");
            }
        }
    }

    fn mask_overlay(&mut self,ui:&Ui,cx:&mut Cx<'_>,paint:&egui::Painter,image:Rect,r:&egui::Response) {
        let scale=image.width().max(image.height()).max(1.);
        let size=glam::Vec2::new(image.width().max(1.),image.height().max(1.));
        let matrix=self.meta.clip_stabilization;
        let point=|at:[f32;2]|{
            let uv=(glam::Vec2::from_array(at)-0.5)*scale/size+0.5;
            clip_pixel(image,matrix.transform_point3(uv.extend(0.)).truncate().to_array())
        };
        let inverse=matrix.inverse();
        let norm=|p:Pos2|{
            let uv=glam::Vec3::new((p.x-image.left())/size.x,(image.bottom()-p.y)/size.y,0.);
            ((inverse.transform_point3(uv).truncate()-0.5)*size/scale+0.5).to_array()
        };
        let (mods,origin)=ui.input(|i|(i.modifiers,i.pointer.press_origin()));
        if self.insertion.is_none()&&r.drag_started_by(PointerButton::Primary)&&let Some(start)=origin {
            let mut closest=if mods.alt{9.}else{4.};
            for spline in &self.movie.splines {
                for (i,k) in spline.knots.iter().enumerate(){
                    let mut pick=|(at,dir)|{
                        let distance=point(at).distance(start);
                        if distance<closest&&(mods.alt||point(k.points[1]).distance(point(at))>5.) {
                            closest=distance;self.feather_drag=Some((start,at,dir));
                        }
                    };
                    if let Some(next)=spline.knots.get(i+1).or_else(||spline.cyclic.then(||&spline.knots[0])){
                        for (u,w,_) in std::iter::once((0.,1.,false)).chain(k.feather.iter().copied()){
                            pick(feather_at(k,next,u,w));
                        }
                    }else if i>0{pick(feather_at(&spline.knots[i-1],k,1.,1.));}
                }
            }
            if self.feather_drag.is_none()&&self.movie.splines.iter().flat_map(|s|&s.knots).any(|k|
                k.points.into_iter().zip(k.selected).any(|(p,s)|s&&point(p).distance(start)<9.))
            {
                self.drag=Some(start);
            }
            let near_point=self.movie.splines.iter().flat_map(|s|&s.knots)
                .any(|k|k.points.into_iter().any(|p|point(p).distance(start)<9.));
            if self.feather_drag.is_none()&&self.drag.is_none()&&!near_point&&mods.is_none()
                && self.movie.splines.iter().any(|spline|spline.knots.iter().enumerate().any(|(i,k)|{
                    let Some(next)=spline.knots.get(i+1).or_else(||spline.cyclic.then(||&spline.knots[0]))else{return false;};
                    (1..24).any(|j|point(feather_point(k,next,j as f32/24.,0.).0).distance(start)<9.)
                }))
            {
                self.curve_drag=Some(start);
            }
        }
        if let Some(start)=self.curve_drag&&let Some(end)=r.interact_pointer_pos(){
            paint.line_segment([start,end],Stroke::new(1.,SELECTED));
            if r.drag_stopped_by(PointerButton::Primary){
                self.curve_drag=None;
                let a=glam::Vec2::from_array(norm(start));
                let b=glam::Vec2::from_array(norm(end));
                let [x,y]=self.region_pixel(r.rect,start);
                let [ex,ey]=self.region_pixel(r.rect,end);
                invoke(cx,"mask.slide_spline_curvature",json!({}),"WINDOW",
                    json!({"event":{"mask_location":a.to_array(),"mask_delta":(b-a).to_array(),
                        "mouse_region_x":x,"mouse_region_y":y,"end_mouse_region_x":ex,"end_mouse_region_y":ey}}));
            }
        }
        let delta=self.drag.zip(r.interact_pointer_pos()).map_or(egui::Vec2::ZERO,|(a,b)|b-a);
        let stroke=Stroke::new(1.5,Color32::from_rgb(104,190,231));
        for spline in &self.movie.splines {
            let size=spline.knots.len();
            let pos=|k:&MaskKnot,i:usize|point(k.points[i])+if k.selected[1]||k.selected[i]{delta}else{egui::Vec2::ZERO};
            for (i,knot) in spline.knots.iter().enumerate() {
                let [l,c,r]=[0,1,2].map(|i|pos(knot,i));
                if let Some(next)=spline.knots.get((i+1)%size).filter(|_|i+1<size||spline.cyclic){
                    paint.add(egui::epaint::CubicBezierShape::from_points_stroke([c,r,pos(next,0),pos(next,1)],false,Color32::TRANSPARENT,stroke));
                    let mut previous=point(feather_at(knot,next,0.,1.).0);
                    let (mut left,mut radius)=(0.,knot.weight);
                    let length=c.distance(r)+r.distance(pos(next,0))+pos(next,0).distance(pos(next,1));
                    for (u,w,selected) in knot.feather.iter().copied().chain(std::iter::once((1.,1.,false))){
                        let weight=(knot.weight*(1.-u)+next.weight*u)*w;
                        let steps=((u-left)*length/12.).ceil().clamp(1.,64.) as u32;
                        for i in 1..=steps {
                            let t=i as f32/steps as f32;
                            let blend=if spline.smooth{t*t*(3.-2.*t)}else{t};
                            let at=point(feather_point(knot,next,left+(u-left)*t,radius+(weight-radius)*blend).0);
                            paint.line_segment([previous,at],Stroke::new(1.,Color32::from_rgb(130,180,115)));
                            previous=at;
                        }
                        (left,radius)=(u,weight);
                        if u<1.{paint.circle_filled(previous,2.6,if selected{SELECTED}else{Color32::from_rgb(150,196,124)});}
                    }
                    let at=point(feather_at(knot,next,0.,1.).0);
                    if at.distance(c)>3. {paint.circle_stroke(at,2.5,Stroke::new(1.,Color32::from_rgb(150,196,124)));}
                }else if i>0{
                    let at=point(feather_at(&spline.knots[i-1],knot,1.,1.).0);
                    if at.distance(c)>3. {paint.circle_stroke(at,2.5,Stroke::new(1.,Color32::from_rgb(150,196,124)));}
                }
                if knot.selected.contains(&true) {
                    paint.line_segment([l,c],Stroke::new(1.,SELECTED));
                    paint.line_segment([c,r],Stroke::new(1.,SELECTED));
                    paint.circle_filled(l,2.5,SELECTED);
                    paint.circle_filled(r,2.5,SELECTED);
                }
                paint.circle_filled(c,3.,if knot.selected[1]{SELECTED}else{stroke.color});
            }
        }
        if let Some((start,feather))=self.insertion&&let Some(end)=r.interact_pointer_pos(){
            paint.circle_stroke(end,5.,Stroke::new(1.,SELECTED));
            if r.drag_stopped_by(PointerButton::Primary){
                self.insertion=None;
                let a=glam::Vec2::from_array(norm(start));
                let b=glam::Vec2::from_array(norm(end));
                let [x,y]=self.region_pixel(r.rect,start);
                let [ex,ey]=self.region_pixel(r.rect,end);
                invoke(cx,if feather{"mask.add_feather_vertex_slide"}else{"mask.add_vertex_slide"},json!({}),"WINDOW",
                    json!({"event":{"mask_location":a.to_array(),"mask_delta":(b-a).to_array(),
                        "mouse_region_x":x,"mouse_region_y":y,"end_mouse_region_x":ex,"end_mouse_region_y":ey}}));
            }
        }
        if r.clicked_by(PointerButton::Primary)&&let Some(at)=r.interact_pointer_pos() {
            if mods.ctrl {
                let location=norm(at);
                if mods.shift{
                    op(cx,"mask.add_feather_vertex_slide",json!({"MASK_OT_add_feather_vertex":{"location":location}}),"WINDOW");
                }else{
                    op(cx,"mask.add_vertex_slide",json!({"MASK_OT_add_vertex":{"location":location}}),"WINDOW");
                }
            }else if !self.movie.mask.is_empty(){
                op(cx,"mask.select",json!({"location":norm(at),"extend":mods.shift,"deselect_all":!mods.shift}),"WINDOW");
            }
        }
        if let Some(((start,location,normal),end))=self.feather_drag.zip(r.interact_pointer_pos()) {
            let local=glam::Vec2::from_array(norm(end))-glam::Vec2::from_array(norm(start));
            let local=normal*normal.dot(local);
            paint.circle_filled(point((glam::Vec2::from_array(location)+local).to_array()),3.,SELECTED);
            if r.drag_stopped_by(PointerButton::Primary) {
                self.feather_drag=None;
                if local!=glam::Vec2::ZERO {
                    let coords=|p:Pos2|{
                        let v=vec2(p.x-r.rect.left(),r.rect.bottom()-p.y);
                        let extent=vec2(self.movie.region[0],self.movie.region[1]);
                        if extent.x>0.&&extent.y>0.{v/r.rect.size().max(Vec2::splat(1.))*extent}else{v}
                    };
                    let (a,b)=(coords(start),coords(end));
                    invoke(cx,"mask.slide_point",json!({"slide_feather":true}),"WINDOW",json!({"event":{
                        "mask_location":location,"mask_delta":local.to_array(),
                        "mouse_region_x":a.x,"mouse_region_y":a.y,"end_mouse_region_x":b.x,"end_mouse_region_y":b.y}}));
                }
            }
        }
        if r.drag_stopped_by(PointerButton::Primary)&&let Some(start)=self.drag.take()
            &&let Some(end)=r.interact_pointer_pos()&&delta!=egui::Vec2::ZERO
        {
            let [x,y]=norm(start);let [u,v]=norm(end);
            op(cx,"transform.translate",json!({"value":[u-x,v-y,0.]}),"WINDOW");
        }
    }

    fn dopesheet(&self,ui:&mut Ui,cx:&mut Cx<'_>,c:&Canvas) {
        let p=c.painter(ui);
        for r in c.rows(self.movie.visible.len()){
            let t=&self.movie.tracks[self.movie.visible[r]];
            c.row_stripe(ui,r,t.selected);
            let y=c.row(r)+c.row_height*0.5;
            if c.label.width()>0.{
                let mut label=c.row_label(ui,r);
                let path=format!("{}.{}",self.owner(),t.path);
                if toggle(&mut label,"Lock Track","L",t.lock){cx.client.set(&path,"lock",json!(!t.lock));}
                if toggle(&mut label,"Hide Track","V",t.hide){cx.client.set(&path,"hide",json!(!t.hide));}
                let rect=label.available_rect_before_wrap();
                let hit=label.interact(rect,label.id().with("track"),egui::Sense::click());
                label.painter().text(rect.left_center(),Align2::LEFT_CENTER,&t.name,FontId::proportional(11.),ui.visuals().text_color());
                if hit.clicked(){self.select_row(ui,cx,r);}
            }
            let lo=t.points.partition_point(|p|p.frame<c.bounds.x[0]).saturating_sub(1);
            let hi=t.points.partition_point(|p|p.frame<=c.bounds.x[1]);
            for i in lo..hi{
                let m=&t.points[i];if m.mute {continue;}
                let color=if t.active{SELECTED}else if t.selected{Color32::from_rgb(111,151,218)}else{Color32::from_rgb(106,127,167)};
                let x=c.x(m.frame);
                if let Some(next)=t.points.get(i+1).filter(|p|!p.mute&&p.frame-m.frame==1.){
                    p.rect_filled(Rect::from_min_max(pos2(x,y-4.),pos2(c.x(next.frame),y+4.)),0.,color.gamma_multiply(0.55));
                }
                if m.keyed {
                    p.add(egui::Shape::convex_polygon(vec![pos2(x-3.,y),pos2(x,y-4.),pos2(x+3.,y),pos2(x,y+4.)],color,Stroke::NONE));
                }else{p.circle_filled(pos2(x,y),2.,color);}
            }
        }
        if c.response.clicked_by(PointerButton::Primary)&&let Some(at)=c.response.interact_pointer_pos(){self.select_row(ui,cx,c.row_at(at.y));}
    }

    fn select_row(&self,ui:&Ui,cx:&mut Cx<'_>,row:usize) {
        if row>=self.movie.visible.len(){return;}
        let extend=ui.input(|i|i.modifiers.shift);
        op(cx,"clip.dopesheet_select_channel",json!({"location":[0.,-27.-row as f32*18.],"extend":extend}),"PREVIEW");
    }

    fn graph(&self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas) {
        let p=c.painter(ui);
        c.graph_values(ui,self.meta.grid_pixels,None);
        for i in self.movie.index.visible(c.bounds){
            let segment=self.movie.graph[i];let track=segment.track.map(|i|&self.movie.tracks[i]);
            let color=match segment.curve {0=>Color32::from_rgb(228,104,105),1=>Color32::from_rgb(121,193,116),
                2=>Color32::from_rgb(143,147,153),_=>Color32::from_rgb(80,117,230)};
            let color=if track.is_none_or(|t|t.active||t.selected){color}else{color.gamma_multiply(0.55)};
            let b=c.point(segment.b);
            if segment.a!=segment.b {p.line_segment([c.point(segment.a),b],Stroke::new(1.,color));}
            if c.body.contains(b)&&(segment.a==segment.b||segment.curve<2&&track.is_some_and(|t|t.active)){
                p.circle_filled(b,2.,color);
            }
        }
        if c.response.clicked_by(PointerButton::Primary)&&let Some(at)=c.response.interact_pointer_pos(){
            let extend=ui.input(|i|i.modifiers.shift);
            op(cx,"clip.graph_select",json!({"location":[c.time(at.x),c.value(at.y)],"extend":extend}),"PREVIEW");
        }
    }
}

fn empty_grid(p:&egui::Painter, image:Rect, zoom:f32) {
    if !image.is_positive() || !zoom.is_finite() || zoom<=0. { return; }
    let mut zoom=zoom;
    let mut divisions=32.;
    while zoom<1. { zoom*=4.; divisions*=0.25; }
    while zoom>=4. { zoom*=0.25; divisions*=4.; }
    p.rect_filled(image,0.,Color32::from_gray(44));
    let bounds=image.intersect(p.clip_rect());
    for (start,end,origin,size,vertical) in [
        (bounds.left(),bounds.right(),image.left(),image.width(),true),
        (bounds.top(),bounds.bottom(),image.top(),image.height(),false),
    ] {
        let interval=size/divisions;
        if divisions<1. || interval<=0. {continue;}
        let first=((start-origin)/interval).ceil() as i32;
        let last=((end-origin)/interval).floor() as i32;
        for index in first..=last {
            let c=if index%4==0 {24} else {24+(20.*(1.-0.25*zoom)) as u8};
            let line=Stroke::new(1.,Color32::from_gray(c));
            let at=(origin+interval*index as f32).round();
            if vertical {p.vline(at,image.y_range(),line);}else{p.hline(image.x_range(),at,line);}
        }
    }
}

fn nav_zoom(delta:Vec2,[scale,horizontal,inverted]:[bool;3])->f32 {
    let motion=if scale {delta.x-delta.y}else if horizontal {delta.x}else{-delta.y};
    (1.+if inverted {-motion/300.}else{motion/300.}).max(f32::EPSILON)
}

fn draw_cursor(p:&egui::Painter,center:Pos2) {
    let diamond=[vec2(-12.8,0.),vec2(0.,-12.8),vec2(12.8,0.),vec2(0.,12.8),vec2(-12.8,0.)]
        .map(|v|center+v);
    p.add(egui::Shape::line(diamond.to_vec(),Stroke::new(1.,Color32::RED)));
    p.extend(egui::Shape::dashed_line(&diamond,Stroke::new(1.,Color32::WHITE),4.,4.));
    for axis in [Vec2::X,Vec2::Y] {
        for sign in [-1.,1.] {
            let endpoints=[center+axis*(5.12*sign),center+axis*(25.6*sign)];
            p.line_segment(endpoints,Stroke::new(1.,Color32::BLACK));
            p.extend(egui::Shape::dashed_line(&endpoints,Stroke::new(1.,Color32::WHITE),1.,1.));
        }
    }
}

impl Clip {
    fn cache_range(&mut self,ui:&Ui,cx:&mut Cx<'_>,rect:Rect) {
        if self.movie.path.is_empty() {self.cache_frame=None;return;}
        let p=ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        let bar=Rect::from_min_max(pos2(rect.left(),rect.bottom()-8.),rect.max);
        let [start,end]=self.meta.scene_range;
        let scale=rect.width()/(end-start+1.).max(1.);
        let x=|frame:f32|rect.left()+(frame-start)*scale;
        p.rect_filled(bar,0.,Color32::from_rgba_unmultiplied(128,128,255,64));
        let hit=Rect::from_min_max(pos2(bar.left(),bar.top()-8.),bar.max);
        let r=ui.interact(hit,ui.id().with("clip-cache-range"),egui::Sense::click_and_drag());
        let down=ui.input(|i|i.pointer.button_down(PointerButton::Primary));
        if r.clicked_by(PointerButton::Primary)||down&&r.is_pointer_button_down_on()||
            self.cache_frame.is_some()&&r.drag_stopped_by(PointerButton::Primary) {
            if let Some(at)=r.interact_pointer_pos() {
                let frame=start+((at.x-rect.left())/scale.max(f32::EPSILON)).trunc();
                if self.cache_frame!=Some(frame) { self.meta.seek(cx,frame,true); }
                self.cache_frame=Some(frame);
            }
        }
        if !down {self.cache_frame=None;}
        let frame=self.cache_frame.unwrap_or(self.meta.frame.floor());
        let pixel=x(frame);
        p.rect_filled(Rect::from_min_size(pos2(pixel,bar.top()),vec2(scale.ceil(),8.)),0.,PLAYHEAD);
        let text=p.layout_no_wrap(format!("{frame:.0}"),FontId::proportional(11.),Color32::WHITE);
        let label=Rect::from_min_size(pos2(pixel+(scale*0.5).round()-(text.size().x+6.)/2.,bar.top()-text.size().y-6.),text.size()+vec2(6.,6.));
        p.rect(label,3.,PLAYHEAD.gamma_multiply(0.94),Stroke::new(1.,PLAYHEAD.gamma_multiply(1.06)),StrokeKind::Inside);
        p.galley(label.center()-text.size()*0.5,text,Color32::WHITE);
        for frame in self.movie.solver.into_iter().flatten().map(|f|f+self.movie.start-1.) {
            if (start..=end).contains(&frame) {
                p.rect_filled(Rect::from_min_size(pos2(x(frame),bar.top()),vec2(2.,8.)),0.,Color32::from_rgb(175,255,0));
            }
        }
    }

    fn navigation(&mut self, ui:&Ui, cx:&mut Cx<'_>, rect:Rect) {
        if !self.movie.navigate { self.navigation=Navigation::default(); return; }
        let Some((zoom,delta))=self.navigation.draw(ui,rect) else {return;};
        if zoom {
            op(cx,"clip.view_zoom",json!({"factor":nav_zoom(delta,self.movie.zoom_drag),"use_cursor_init":false}),"WINDOW");
        } else {
            let scale=self.movie.aperture.map_or(1.,|v|v.0).max(f32::EPSILON);
            op(cx,"clip.view_pan",json!({"offset":[-delta.x/scale,delta.y/scale]}),"WINDOW");
        }
    }
}

impl Editor for Clip {
    fn space(&self)->Space {self.space}
    fn body(&mut self,ui:&mut Ui,cx:&mut Cx<'_>) {
        self.refresh(cx);
        if let Some(error)=&self.error{ui.colored_label(ui.visuals().error_fg_color,error);}
        let mut rect=allocate(ui);
        let masking=self.meta.mode=="MASK";
        let graph=!masking&&self.meta.view=="GRAPH";
        let dope=!masking&&self.meta.view=="DOPESHEET";
        if graph||dope {
            let width = if dope { CHANNEL } else { 0. };
            let kind = if graph { CanvasKind::ClipGraph } else { CanvasKind::ClipDopeSheet };
            let c=self.view.canvas(ui,rect,&self.meta,width,self.movie.visible.len(),18.,kind);
            cx.register_region("PREVIEW",c.window_rect());
            if dope{cx.register_region("CHANNELS",Rect::from_min_max(c.rect.min,pos2(c.label.right(),c.rect.bottom())));}
            if graph{self.graph(ui,cx,&c);}else{self.dopesheet(ui,cx,&c);}
            self.view.transport_canvas(ui,cx,&c,&self.meta,true);
            return;
        }
        let left = if self.meta.toolbar { SIDEBAR } else { 0. };
        let right = if self.meta.sidebar { SIDEBAR } else { 0. };
        let scale = (rect.width() / (left + right + 1.)).min(1.);
        if left > 0. {
            let pane=Rect::from_min_max(rect.min,pos2(rect.left()+left*scale,rect.bottom()));
            rect.min.x=pane.right();
            cx.register_region("TOOLS",pane);
            ui.scope_builder(egui::UiBuilder::new().id_salt("clip-tools").max_rect(pane),|ui|{
                ui.set_clip_rect(ui.clip_rect().intersect(pane));
                tools_sidebar(ui,cx);
            });
        }
        if right > 0. {
            let pane=Rect::from_min_max(pos2(rect.right()-right*scale,rect.top()),rect.max);
            rect.max.x=pane.left();
            cx.register_region("UI",pane);
            ui.scope_builder(egui::UiBuilder::new().id_salt("clip-sidebar").max_rect(pane),|ui|{
                ui.set_clip_rect(ui.clip_rect().intersect(pane));
                crate::layout_data::sidebar(ui,cx,crate::layout_data::Request::region("UI"),&mut self.sidebar_tab);
            });
        }
        cx.register_region("WINDOW",rect);
        if ui.input(|i|i.modifiers.is_none()&&i.pointer.button_pressed(PointerButton::Extra1)
            &&i.pointer.hover_pos().is_some_and(|p|rect.contains(p))) {
            op(cx,"clip.view_selected",json!({}),"WINDOW");
        }
        self.footage(ui,cx,rect);
        self.cache_range(ui,cx,rect);
        self.navigation(ui,cx,rect);
    }
}


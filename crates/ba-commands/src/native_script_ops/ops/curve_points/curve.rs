use super::*;
use ba_core::dom::{LegacyEditPoint, LegacyEditSpline};
use glam::{Mat4,Vec2,Vec3};
use super::super::viewport::Viewport;

const SEL: [&str;3] = [".selection_handle_left", ".selection", ".selection_handle_right"];
const CO: [&str;3] = ["handle_left", "position", "handle_right"];

fn edit(e: &NativeEngine,t:&Targets,types:&[i64]) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| types.contains(&v.int("type")) && v.int("mode") & 1 != 0 && v.ptr("id.lib") == 0
        && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)))
}
pub(super) fn legacy_pick_poll(e:&NativeEngine,t:&Targets,mode:&str) -> bool {
    mode=="EDIT" && edit(e,t,&[2,3]) && super::super::viewport::region_data(e,t).is_some()
}
pub(super) fn legacy_pen_poll(e:&NativeEngine,t:&Targets,_:&str) -> bool { edit(e,t,&[2]) }
pub(super) fn modern_pick_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    super::super::hair_edit::selection_poll(e,t,mode)
}
pub(super) fn font_poll(e:&NativeEngine,t:&Targets,_:&str) -> bool { edit(e,t,&[4]) }

pub(super) fn event(t: &Targets) -> Option<(Vec2, Vec2)> {
    let event = t.member_value("event")?;
    let coord = |v: &Value, name| v.get(name)?.as_f64().map(|v| v as f32).filter(|v| v.is_finite());
    let point = |v: &Value| Some(Vec2::new(coord(v, "x")?, coord(v, "y")?));
    let path = event.get("path").and_then(Value::as_array);
    let start = coord(event, "mouse_region_x").zip(coord(event, "mouse_region_y"))
        .map(|(x, y)| Vec2::new(x, y))
        .or_else(|| path.and_then(|samples| point(samples.first()?)))?;
    let end = path.and_then(|samples| point(samples.last()?)).unwrap_or(start);
    Some((start, Vec2::new(
        coord(event, "end_mouse_region_x").unwrap_or(end.x),
        coord(event, "end_mouse_region_y").unwrap_or(end.y),
    )))
}

struct Screen { viewport:Viewport, world:Mat4, local:Mat4, handle_display:i64 }
impl Screen {
    fn of(e:&NativeEngine,t:&Targets,object:Handle) -> Rna<Option<Self>> {
        let Ok(viewport)=Viewport::from_context(e,t) else {return Ok(None);};
        let world=Mat4::from_cols_array(&e.object_world_matrix(object)?);
        let local=world.inverse();
        let handle_display=t.area_space(e).and_then(|(_,h)|e.value(h).ok()).map_or(0,|space|space.int("overlay.handle_display"));
        Ok(local.is_finite().then_some(Self{viewport,world,local,handle_display}))
    }
    fn project(&self,p:Vec3) -> Option<Vec2> {
        let p=self.world.transform_point3(p);
        if self.viewport.clipped(p) {return None;}
        let p=self.viewport.project_depth(p)?;
        let pixel=p.truncate();
        ((-1. ..=1.).contains(&p.z) && pixel.cmpge(Vec2::ZERO).all() && pixel.cmplt(self.viewport.size).all()).then_some(pixel)
    }
    fn segment(&self,a:Vec3,b:Vec3)->Option<(Vec2,Vec2,f32,f32)> {
        let (a,b)=(self.world.transform_point3(a),self.world.transform_point3(b));
        let (p,q)=(self.viewport.clip(a),self.viewport.clip(b));
        if !p.is_finite() || !q.is_finite() {return None;}
        let (mut lo,mut hi)=(0_f32,1_f32);
        let mut plane=|u:f32,v:f32|{
            if u<0. {
                if v<0. {return false;}
                lo=lo.max(u/(u-v));
            } else if v<0. {
                hi=hi.min(u/(u-v));
            }
            lo<=hi
        };
        if !plane(p.w-1e-6,q.w-1e-6) {return None;}
        for i in 0..3 {
            if !plane(p.w+p[i],q.w+q[i]) || !plane(p.w-p[i],q.w-q[i]) {return None;}
        }
        if let Some(planes)=self.viewport.clip_planes {
            for coeff in planes.chunks_exact(4) {
                let coeff=glam::Vec4::from_slice(coeff);
                if !plane(coeff.dot(a.extend(1.)),coeff.dot(b.extend(1.))) {return None;}
            }
        }
        let (a,b)=(p.lerp(q,lo),p.lerp(q,hi));
        let project=|c:glam::Vec4|(c.truncate().truncate()/c.w+Vec2::ONE)*self.viewport.size*0.5;
        Some((project(a),project(b),lo,hi))
    }
    fn plane(&self,m:Vec2) -> Option<Vec3> {
        let (near,far)=self.viewport.ray(m)?;
        let a=self.local.transform_point3(near);
        let d=self.local.transform_vector3(far-near);
        (d.z.abs() > 1e-6).then(|| a-d*(a.z/d.z))
    }
    fn at_depth(&self,m:Vec2,reference:Vec3) -> Vec3 {
        self.local.transform_point3(self.viewport.world_at(m,self.world.transform_point3(reference)))
    }
}

fn target(e:&NativeEngine,t:&Targets) -> Rna<Option<(Handle,Handle)>> {
    let Some(ob) = t.active(e) else { return Ok(None); };
    Ok(e.ptr(ob,"data")?.map(|d|(ob,d)))
}
fn edit_objects(e:&NativeEngine,t:&Targets,kind:&[i64])->Rna<Vec<(Handle,Handle)>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for ob in t.active(e).into_iter().chain(t.selected(e)?) {
        let v = e.value(ob)?;
        let modes=if kind==[27] {1|(1<<12)}else{1};
        if !kind.contains(&v.int("type")) || v.int("mode") & modes == 0 { continue; }
        if let Some(d) = e.ptr(ob,"data")? {
            if e.value(d)?.ptr("id.lib") == 0 && seen.insert(d.old()) { out.push((ob,d)); }
        }
    }
    Ok(out)
}

pub(super) fn legacy_selection(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets,path:bool) -> Rna<&'static str> {
    let miss = if path { "PASS_THROUGH" } else { CANCELLED };
    let Some((mouse,_)) = event(t).filter(|_|t.invoked()) else { return Ok("PASS_THROUGH"); };
    let mut nearest = None;
    let mut best = 12.0;
    for (ob,curve) in edit_objects(e,t,&[2,3])? {
        let Some(screen) = Screen::of(e,t,ob)? else { continue; };
        for (i,spline) in e.collection_items(curve,"splines")?.into_iter().enumerate() {
            let value = e.legacy_edit_spline(spline)?;
            if let Some((j,_,dist)) = nearest_point(&screen,&value,mouse,best,false) {
                best=dist;
                nearest=Some((ob,curve,spline,i,j));
            }
        }
    }
    let Some((ob,curve,spline,i,j)) = nearest else { return Ok(miss); };
    let result = e.legacy_curve_pick_path(curve,spline,i,j,!boolean(a,"deselect",false)?,path)?;
    if path && result == FINISHED && e.active_object() != Some(ob) { e.select(&e.selected_objects()?,Some(ob))?; }
    Ok(result)
}

fn nearest_point(screen:&Screen,spline:&LegacyEditSpline,mouse:Vec2,mut best:f32,modern:bool)->Option<(usize,usize,f32)> {
    let mut result = None;
    for (i,p) in spline.points.iter().enumerate().filter(|(_,p)| !p.hidden) {
        let test=[p.handles[0],p.co,p.handles[1]];
        let handles=spline.kind==1 && (screen.handle_display==1 || screen.handle_display==0 && p.selected());
        for side in if modern {[1,0,2]}else{[0,1,2]} {
            if side!=1 && !handles {continue;}
            if let Some(q) = screen.project(test[side]) {
                let d=if modern {mouse.distance(q)}else{(mouse-q).abs().element_sum()};
                if d<best { best=d; result=Some((i,side,d)); }
            }
        }
    }
    result
}

fn nearest_line(mouse:Vec2,a:Vec2,b:Vec2)->(f32,f32) {
    let d = b-a;
    let t = if d.length_squared() > 0. { ((mouse-a).dot(d)/d.length_squared()).clamp(0.,1.) } else { 0. };
    (mouse.distance(a+d*t),t)
}

fn nearest_segment(screen:&Screen,s:&LegacyEditSpline,mouse:Vec2,mut best:f32)->Option<(usize,f32,f32)> {
    let n = s.points.len();
    let mut hit = None;
    for i in 0..if s.flags[0]&1 != 0 { n } else { n.saturating_sub(1) } {
        let a = s.points[i]; let b=s.points[(i+1)%n];
        if a.hidden && b.hidden { continue; }
        let mut last=a.co;
        let steps = if s.kind==1 { s.resolution[0].max(1) as usize } else { 1 };
        for step in 1..=steps {
            let t=step as f32/steps as f32;
            let q=if s.kind==1 { bezier(a.co,a.handles[1],b.handles[0],b.co,t) } else { a.co.lerp(b.co,t) };
            if let Some((from,to,lo,hi))=screen.segment(last,q) {
                let (distance,f)=nearest_line(mouse,from,to);
                let f=lo+(hi-lo)*f;
                if distance<best { best=distance; hit=Some((i,(step as f32-1.+f)/steps as f32,distance)); }
            }
            last=q;
        }
    }
    hit
}
fn bezier(a:Vec3,b:Vec3,c:Vec3,d:Vec3,t:f32)->Vec3 {
    a.lerp(b,t).lerp(b.lerp(c,t),t).lerp(b.lerp(c,t).lerp(c.lerp(d,t),t),t)
}

fn modern_splines(e:&NativeEngine,data:Handle) -> Rna<Vec<LegacyEditSpline>> {
    let offsets=e.api_curves_offsets(data)?;
    let n=offsets.len()-1;
    if n==0 {return Ok(Vec::new());}
    let kinds=e.curves_int_attribute(data,"curve_type","CURVE",0)?;
    let closed=e.curves_int_attribute(data,"cyclic","CURVE",0)?;
    let positions=e.curves_attribute_get_floats(data,"position",3)?;
    let resolution=e.curves_resolution(data)?;
    let has_bezier=kinds.contains(&2);
    let left=if has_bezier { e.curves_attribute_get_floats(data,CO[0],3).unwrap_or_default() } else { Vec::new() };
    let right=if has_bezier { e.curves_attribute_get_floats(data,CO[2],3).unwrap_or_default() } else { Vec::new() };
    let types=[e.curves_int_attribute(data,"handle_type_left","POINT",0)?,e.curves_int_attribute(data,"handle_type_right","POINT",0)?];
    let domain=if e.value(data)?.int("selection_domain")==4 {"CURVE"} else {"POINT"};
    let selected=e.curves_int_attribute(data,SEL[1],domain,1)?;
    let left_sel=if has_bezier && domain=="POINT" { Some(e.curves_int_attribute(data,SEL[0],"POINT",1)?) } else { None };
    let right_sel=if has_bezier && domain=="POINT" { Some(e.curves_int_attribute(data,SEL[2],"POINT",1)?) } else { None };
    let radii=e.curves_attribute_get_floats(data,"radius",1).unwrap_or_default();
    let mut rows=Vec::with_capacity(n);
    for i in 0..n {
        let mut points=Vec::with_capacity(offsets[i+1]-offsets[i]);
        for j in offsets[i]..offsets[i+1] {
            let co=Vec3::from_slice(&positions[j*3..j*3+3]);
            let get=|coords:&[f32]| coords.get(j*3..j*3+3).map_or(co,Vec3::from_slice);
            let point_selected=selected[if domain=="CURVE" {i}else{j}]!=0;
            points.push(LegacyEditPoint {co,handles:[get(&left),get(&right)],handle_types:[i64::from(types[0][j]),i64::from(types[1][j])],
                selection:[left_sel.as_ref().map_or(point_selected,|s|s[j]!=0),point_selected,right_sel.as_ref().map_or(point_selected,|s|s[j]!=0)],
                hidden:false,nurbs_weight:1.,radius:radii.get(j).copied().unwrap_or(0.01),tilt:0.,softbody_weight:1.});
        }
        rows.push(LegacyEditSpline {kind:if kinds[i]==2{1}else{0},size:[points.len(),1],flags:[i64::from(closed[i]!=0),0],order:[4,1],resolution:[resolution[i] as i64,1],material:0,smooth:true,points});
    }
    Ok(rows)
}

pub(super) fn modern_selection(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets) -> Rna<&'static str> {
    let Some((mouse,_))=event(t).filter(|_|t.invoked()) else { return Ok("PASS_THROUGH"); };
    let mut nearest=None;
    let mut best=12.0;
    for (ob,data) in edit_objects(e,t,&[27])? {
        let Some(screen)=Screen::of(e,t,ob)? else {continue;};
        for (i,spline) in modern_splines(e,data)?.iter().enumerate() {
            let distance=nearest_segment(&screen,spline,mouse,best).map(|(_,_,d)|d).unwrap_or(best);
            let distance=nearest_point(&screen,spline,mouse,distance,true).map(|(_,_,d)|d).unwrap_or(distance);
            if distance<best { best=distance; nearest=Some((data,i)); }
        }
    }
    let Some((data,i))=nearest else {return Ok(CANCELLED);};
    let val=u8::from(!boolean(a,"deselect",false)?);
    let per=e.value(data)?.int("selection_domain")==4;
    let offsets=e.api_curves_offsets(data)?;
    let bezier=e.curves_int_attribute(data,"curve_type","CURVE",0)?.contains(&2);
    for name in if per || !bezier { &SEL[1..2] } else { &SEL[..] } {
        let mut column=e.curves_int_attribute(data,name,if per{"CURVE"}else{"POINT"},1)?;
        if per {column[i]=val;} else {column[offsets[i]..offsets[i+1]].fill(val);}
        e.curves_bool_attribute_set(data,name,per,column)?;
    }
    Ok(FINISHED)
}

pub(super) fn font_selection(e:&mut NativeEngine,t:&Targets) -> Rna<&'static str> {
    let Some((ob,data))=target(e,t)? else { return Ok(CANCELLED); };
    let Some((start,end))=event(t).filter(|_|t.invoked()) else { return Ok("PASS_THROUGH"); };
    let Some(view)=Screen::of(e,t,ob)? else { return Ok(CANCELLED); };
    let Some(first)=view.plane(start) else {return Ok(CANCELLED);};
    let mut points=vec![first.truncate().to_array()];
    for m in pen_motion(t,start,end).into_iter().filter(|m|m.from!=m.to) {
        if let Some(co)=view.plane(m.to) {points.push(co.truncate().to_array());}
    }
    if let Some(release)=view.plane(end) {points.push(release.truncate().to_array());}
    Ok(done(e.legacy_font_pick_selection(ob,data,&points)?))
}

pub(super) fn font_unlink(e:&mut NativeEngine,t:&Targets) -> Rna<&'static str> {
    let invalid=||ShimError::invalid("Incorrect context for running font unlink");
    let pointer=t.member("button_pointer").ok_or_else(invalid)?;
    let property=t.member_value("button_prop").and_then(Value::as_str).ok_or_else(invalid)?;
    Ok(done(e.unlink_text_font(pointer,property)?))
}

fn new_point(co:Vec3,handle:i64,radius:f32)->LegacyEditPoint {
    LegacyEditPoint {co,handles:[co;2],handle_types:[handle;2],selection:[true;3],hidden:false,
        nurbs_weight:1.,radius,tilt:0.,softbody_weight:1.}
}

fn split(s:&mut LegacyEditSpline,i:usize,t:f32)->LegacyEditPoint {
    let j=(i+1)%s.points.len();
    let a=s.points[i]; let b=s.points[j];
    let mut new=new_point(a.co.lerp(b.co,t),0,a.radius+(b.radius-a.radius)*t);
    new.tilt=a.tilt+(b.tilt-a.tilt)*t;
    new.nurbs_weight=a.nurbs_weight+(b.nurbs_weight-a.nurbs_weight)*t;
    new.softbody_weight=a.softbody_weight+(b.softbody_weight-a.softbody_weight)*t;
    if s.kind==1 {
        let p=a.co.lerp(a.handles[1],t); let q=a.handles[1].lerp(b.handles[0],t); let r=b.handles[0].lerp(b.co,t);
        new.handles=[p.lerp(q,t),q.lerp(r,t)];
        new.co=new.handles[0].lerp(new.handles[1],t);
        s.points[i].handles[1]=p; s.points[j].handles[0]=r;
        s.points[i].handle_types[1]=0; s.points[j].handle_types[0]=0;
    }
    new
}

pub(in super::super) fn auto_handles(p:Vec3,left:Vec3,right:Vec3,types:[u8;2],handles:&mut [Vec3;2]){
    let incoming=p-left;
    let outgoing=right-p;
    let len=|v:Vec3| {let d=v.length();if d==0. {1.}else{d}};
    let (a,b)=(len(incoming),len(outgoing));
    if types.contains(&1) {
        let dir=incoming/a+outgoing/b;
        let scale=dir.length()*2.5614;
        if scale!=0. {
            if types[0]==1{handles[0]=p-dir*(a.min(5.*b)/scale);}
            if types[1]==1{handles[1]=p+dir*(b.min(5.*a)/scale);}
        }
    }
    if types[0]==2{handles[0]=p+(left-p)/3.;}
    if types[1]==2{handles[1]=p+(right-p)/3.;}
    for i in 0..2 {
        if types[i]==3&&types[1-i]!=3 {
            let dir=(handles[1-i]-p).normalize_or_zero();
            if dir!=Vec3::ZERO {handles[i]=p-dir*handles[i].distance(p);}
        }
    }
}

fn update_auto_handles(s:&mut LegacyEditSpline) {
    let n=s.points.len();
    if s.kind!=1 || n<2 {return;}
    for i in 0..n {
        let p=s.points[i].co;
        let left=if i>0 || s.flags[0]&1!=0 { s.points[(i+n-1)%n].co } else { p*2.-s.points[i+1].co };
        let right=if i+1<n || s.flags[0]&1!=0 { s.points[(i+1)%n].co } else { p*2.-s.points[i-1].co };
        let point=&mut s.points[i];
        auto_handles(p,left,right,point.handle_types.map(|v|v as u8),&mut point.handles);
    }
}

#[derive(Clone,Copy)]
enum PointEdit { Drop(usize), Insert(usize,usize,usize,f32) }

#[derive(Clone,Copy,Default)]
struct Motion {
    from:Vec2, to:Vec2, shift:bool, ctrl:bool, alt:bool, space:bool, toggle_align:bool, link:bool,
}

fn pen_motion(t:&Targets,start:Vec2,end:Vec2)->Vec<Motion>{
    let Some(event)=t.member_value("event") else {return Vec::new();};
    let mut state=Motion{from:start,to:start,..Default::default()};
    let mut out=Vec::new();
    let read=|state:&mut Motion,v:&Value|{
        let toggle=|name,field:&mut bool|if let Some(b)=v.get(name).and_then(Value::as_bool){*field=b;};
        let before=state.shift;
        toggle("shift",&mut state.shift);
        toggle("ctrl",&mut state.ctrl);
        toggle("alt",&mut state.alt);
        toggle("space",&mut state.space);
        state.toggle_align=before!=state.shift;
        let pressed=v.get("value").and_then(Value::as_str)!=Some("RELEASE");
        match v.get("type").and_then(Value::as_str){
            Some("LEFT_SHIFT")=>{state.toggle_align=state.shift!=pressed;state.shift=pressed;}
            Some("LEFT_CTRL")=>state.ctrl=pressed,
            Some("LEFT_ALT")=>state.alt=pressed,
            Some("SPACE")=>state.space=pressed,
            Some("RIGHT_CTRL") if pressed=>state.link=!state.link,
            _=>{}
        }
    };
    read(&mut state,event);
    if let Some(path)=event.get("path").and_then(Value::as_array){
        for v in path {
            let key=|k|v.get(k).and_then(Value::as_f64).map(|v|v as f32).filter(|v|v.is_finite());
            state.from=state.to;
            if let Some((x,y))=key("x").zip(key("y")){state.to=Vec2::new(x,y);}
            let was_toggle=state.toggle_align;
            read(&mut state,v);
            state.toggle_align|=was_toggle;
            out.push(state);
            state.toggle_align=false;
        }
    }
    state.from=state.to;
    state.to=end;
    if out.is_empty() || state.from!=state.to || state.toggle_align {out.push(state);}
    out
}

fn move_pen_point(
    view:&Screen, spline:&mut LegacyEditSpline, index:usize, side:usize, motion:&[Motion], modern:bool, added:bool,
){
    if spline.kind!=1 {let p=&mut spline.points[index];for m in motion {
        p.translate(view.at_depth(m.to,p.co)-view.at_depth(m.from,p.co));
    }return;}
    let handle=side/2;
    let mut dragged=false;
    for m in motion {
        if !modern && m.toggle_align {
            let p=&mut spline.points[index];
            p.handle_types=if p.handle_types==[0;2]{[3;2]}else{[0;2]};
        }
        let delta=m.to-m.from;
        if delta==Vec2::ZERO {continue;}
        if !modern && m.ctrl && spline.points.len()>1 {
            let len=spline.points.len();
            let adjacent=if index==0 {Some((1,0))}else if index+1==len{Some((index-1,1))}
                else if side==0 {Some((index-1,1))}else if side==2{Some((index+1,0))}else{None};
            if let Some((i,h))=adjacent {
                let p=&mut spline.points[i];
                p.handle_types=[0;2];
                p.handles[h]+=view.at_depth(m.to,p.handles[h])-view.at_depth(m.from,p.handles[h]);
            }
            continue;
        }
        let p=&mut spline.points[index];
        if (!added && side==1) || if modern {m.alt}else{m.space} {
            p.translate(view.at_depth(m.to,p.co)-view.at_depth(m.from,p.co));
            continue;
        }
        if added && !dragged {
            p.handles=[p.co;2];
            if modern || !m.toggle_align {p.handle_types=[3;2];}
        }
        let mut dest=p.handles[handle]+view.at_depth(m.to,p.co)-view.at_depth(m.from,p.co);
        if modern && m.shift && !m.ctrl {
            if let Some((start,end))=view.project(p.co).zip(view.project(dest)){
                let offset=end-start;
                let step=std::f32::consts::FRAC_PI_4;
                let angle=(offset.y.atan2(offset.x)/step).round()*step;
                let snapped=Vec2::new(angle.cos(),angle.sin())*offset.length();
                dest=view.at_depth(start+snapped,p.co);
            }
        } else if !modern && m.alt {
            let direction=(p.handles[handle]-p.co).normalize_or_zero();
            if direction!=Vec3::ZERO {dest=p.co+direction*dest.distance(p.co);}
        }
        if modern && m.ctrl {p.handle_types=[0;2];}
        else if p.handle_types[handle]==1 {p.handle_types=[3;2];}
        else if p.handle_types[handle]==2 {p.handle_types[handle]=0;}
        p.handles[handle]=dest;
        if !modern && m.link {
            p.handles[1-handle]=2.*p.co-dest;
        } else if p.handle_types==[3;2] && (modern || !m.alt) {
            let length=if added && !dragged {dest.distance(p.co)}else{p.handles[1-handle].distance(p.co)};
            p.handles[1-handle]=p.co+(p.co-dest).normalize_or_zero()*length;
        }
        dragged=true;
    }
}

fn extrude_legacy_endpoints(
    splines: &mut [LegacyEditSpline],
    view: &Screen,
    mouse: Vec2,
    use_plane: bool,
    handle: i64,
    changed: &mut std::collections::BTreeSet<usize>,
) -> (Option<usize>, bool) {
    let mut center=Vec3::ZERO;
    let mut count=0;
    for (s,spline) in splines.iter_mut().enumerate() {
        let len=spline.points.len();
        let open=spline.flags[0]&1==0;
        for (i,point) in spline.points.iter_mut().enumerate() {
            if !point.hidden && point.selected() {
                if open && (i==0 || i+1==len) {
                    center+=point.co;
                    count+=1;
                } else {
                    point.select(false);
                    changed.insert(s);
                }
            }
        }
    }
    if count==0 {return (None,false);}
    center/=count as f32;
    let target=if use_plane {view.plane(mouse).unwrap_or(center)}else{view.at_depth(mouse,center)};
    let delta=target-center;
    let mut active=None;
    let mut active_is_first=false;
    for (i,spline) in splines.iter_mut().enumerate().filter(|(_,s)|s.flags[0]&1==0) {
        let len=spline.points.len();
        if len==0 {continue;}
        let first=spline.points[0];
        let last=spline.points[len-1];
        let add_first=first.selected() && !first.hidden;
        let add_last=len>1 && last.selected() && !last.hidden;
        if !add_first && !add_last {continue;}
        let make = |mut point: LegacyEditPoint, at_start: bool| {
            point.translate(delta);
            point.select(true);
            if spline.kind==1 {
                point.handle_types=[handle;2];
                point.selection=[at_start,false,!at_start];
            }
            point
        };
        let prepend=add_first.then(||make(first,true));
        let append=add_last.then(||make(last,false));
        if let Some(p)=append {
            spline.points[len-1].select(false);
            spline.points.push(p);
        }
        if let Some(p)=prepend {
            spline.points[0].select(false);
            spline.points.insert(0,p);
        }
        spline.size[0]=spline.points.len();
        changed.insert(i);
        active=Some(i);
        active_is_first=add_first;
    }
    (active,active_is_first)
}

fn endpoint_positions(splines:&[LegacyEditSpline])->impl Iterator<Item=Vec3>+'_ {
    splines.iter().filter(|s|s.flags[0]&1==0 || s.points.len()==1)
        .flat_map(|s|s.points.first().into_iter().chain(s.points.last().filter(|_|s.points.len()>1)))
        .filter(|p|p.selected()).map(|p|p.co)
}

fn extrude_modern_endpoints(
    splines: &mut [LegacyEditSpline], view: &Screen, mouse: Vec2, center:Vec2, handle: i64, radius: f32,
    edits: &mut Vec<(usize,PointEdit)>,
) -> Option<usize> {
    let selected_end=|p: &LegacyEditPoint| p.selected() && !p.hidden;
    let mut active=None;
    for (i,s) in splines.iter_mut().enumerate() {
        let len=s.points.len();
        if len==0 {continue;}
        let first=s.points[0];
        let last=s.points[len-1];
        let open=s.flags[0]&1==0;
        let prepend=open && len>1 && selected_end(&first);
        let append=(open || len==1) && selected_end(&last);
        for p in &mut s.points {p.select(false);}
        if !prepend && !append {continue;}
        let make=|mut p: LegacyEditPoint, at_start: bool| {
            let position=view.viewport.project(view.world.transform_point3(p.co))
                .map_or_else(||p.co+view.at_depth(mouse,p.co)-view.at_depth(center,p.co),
                    |pixel|view.at_depth(pixel+mouse-center,Vec3::ZERO));
            p.translate(position-p.co);
            p.radius=radius;
            p.handle_types=[handle;2];
            p.selection=[at_start,s.kind!=1,!at_start];
            p
        };
        let start=prepend.then(||make(first,true));
        let end=append.then(||make(last,false));
        if let Some(p)=end {
            s.points.push(p);
            edits.push((i,PointEdit::Insert(len,len-1,len-1,0.)));
        }
        if let Some(p)=start {
            s.points.insert(0,p);
            edits.push((i,PointEdit::Insert(0,0,0,0.)));
        }
        s.flags[0]&=!1;
        s.size[0]=s.points.len();
        update_auto_handles(s);
        active=Some(i);
    }
    active
}

fn move_pen_segment(view:&Screen,s:&mut LegacyEditSpline,i:usize,j:usize,t:f32,motion:&[Motion],modern:bool) {
    for m in motion.iter().filter(|m|m.from!=m.to) {
        let (mut a,mut b)=(s.points[i],s.points[j]);
        if s.kind!=1 {
            let co=a.co.lerp(b.co,t);
            let delta=view.at_depth(m.to,co)-view.at_depth(m.from,co);
            if !a.hidden {s.points[i].translate(delta);}
            if !b.hidden {s.points[j].translate(delta);}
            continue;
        }
        let (i,j,h,k)=if a.hidden {
            std::mem::swap(&mut a,&mut b);
            (j,i,0,1)
        } else {(i,j,1,0)};
        let t=if modern {t} else {t.clamp(0.1,0.9)};
        let u=1.-t;
        let denom=3.*u*t;
        if denom==0. {continue;}
        let depth=if modern {a.co}else{bezier(a.co,a.handles[h],b.handles[k],b.co,t)};
        let mouse=view.at_depth(m.to,depth);
        let gap=a.handles[h]-b.handles[k];
        let first=(mouse-a.co*u.powi(3)-b.co*t.powi(3))/denom+gap*t;
        for (index,mut p,side,co) in [(i,a,h,first),(j,b,k,first-gap)] {
            if p.hidden {continue;}
            let opposite=1-side;
            if modern {
                p.handle_types[side]=0;
                if p.handle_types[opposite]==3 {p.handle_types[opposite]=0;}
            } else {
                for h in 0..2 {
                    match p.handle_types[h] {
                        1=>p.handle_types=[3;2],
                        2=>p.handle_types[h]=0,
                        _=>{}
                    }
                }
                if p.handle_types[opposite]==3 {
                    let length=p.handles[opposite].distance(p.co);
                    p.handles[opposite]=p.co+(p.co-co).normalize_or_zero()*length;
                }
            }
            p.handles[side]=co;
            s.points[index]=p;
        }
        if modern {update_auto_handles(s);}
    }
}

const PEN_POINT_DISTANCE:f32=75.*0.3;
const PEN_EDGE_DISTANCE:f32=75.*0.2;

#[derive(Clone,Copy)]
enum PenPick {Point(usize,usize,usize,f32),Edge(usize,usize,f32,f32)}

impl PenPick {
    fn nearer(self,old:Self,pixel_size:f32)->bool {
        match (self,old) {
            (Self::Point(_,_,_,p),Self::Edge(_,_,_,q))=>p<PEN_POINT_DISTANCE*pixel_size*0.7 || p*p*0.1<q*q,
            (Self::Edge(_,_,_,p),Self::Point(_,_,_,q))=>q>=PEN_EDGE_DISTANCE*pixel_size*0.7 && p*p<q*q*0.1,
            (Self::Point(_,_,_,p),Self::Point(_,_,_,q)) | (Self::Edge(_,_,_,p),Self::Edge(_,_,_,q))=>p<q,
        }
    }
}

fn pen_pixel_size(t:&Targets)->f32 {
    t.member_value("event").and_then(|e|e.get("pixel_size")).and_then(Value::as_f64)
        .filter(|v|v.is_finite()&&*v>0.).unwrap_or(1.) as f32
}

fn legacy_pen_pick(view:&Screen,splines:&[LegacyEditSpline],mouse:Vec2,pixel_size:f32)->Option<PenPick> {
    let threshold=PEN_EDGE_DISTANCE*pixel_size;
    let point=splines.iter().enumerate().filter_map(|(s,v)|
        nearest_point(view,v,mouse,threshold,false).map(|(i,h,d)|(s,i,h,d,v.kind==1)))
        .min_by(|a,b|a.3.total_cmp(&b.3).then_with(||b.4.cmp(&a.4)))
        .map(|(s,i,h,d,_)|PenPick::Point(s,i,h,d));
    point.or_else(||splines.iter().enumerate().filter(|(_,s)|s.size[1]<=1).filter_map(|(s,v)|
        nearest_segment(view,v,mouse,threshold).map(|(i,f,d)|(s,i,f,d)))
        .min_by(|a,b|a.3.total_cmp(&b.3)).map(|(s,i,f,d)|PenPick::Edge(s,i,f,d)))
}

fn modern_pen_project(view:&Screen,active_to_world:Mat4,p:Vec3)->Vec2 {
    view.viewport.project(active_to_world.transform_point3(p)).unwrap_or_default()
}

fn modern_pen_picks(view:&Screen,active_to_world:Mat4,splines:&[LegacyEditSpline],mouse:Vec2,pixel_size:f32,
    group:usize,hit:&mut Option<(usize,PenPick)>){
    let project=|p|modern_pen_project(view,active_to_world,p);
    let mut consider=|pick:PenPick,limit:f32| {
        let distance=match pick{PenPick::Point(..,d)|PenPick::Edge(..,d)=>d};
        if distance<=limit*pixel_size && hit.is_none_or(|(_,old)|pick.nearer(old,pixel_size)) {
            *hit=Some((group,pick));
        }
    };
    for side in [1,0,2] {
        for (s,spline) in splines.iter().enumerate() {
            for (i,p) in spline.points.iter().enumerate() {
                if side!=1 && (spline.kind!=1 || view.handle_display==2
                    || view.handle_display==0 && !p.selected()){continue;}
                let co=if side==1{p.co}else{p.handles[side/2]};
                consider(PenPick::Point(s,i,side,mouse.distance(project(co))),PEN_POINT_DISTANCE);
            }
        }
    }
    for (s,spline) in splines.iter().enumerate(){
        let n=spline.points.len();
        for i in 0..n.saturating_sub(usize::from(spline.flags[0]&1==0)){
            let (a,b)=(spline.points[i],spline.points[(i+1)%n]);
            let mut last=project(a.co);
            let steps=if spline.kind==1 && (a.handle_types[1]!=2 || b.handle_types[0]!=2){
                spline.resolution[0].max(1) as usize
            }else{1};
            for j in 1..=steps {
                let p=if j==steps{b.co}else{bezier(a.co,a.handles[1],b.handles[0],b.co,j as f32/steps as f32)};
                let p=project(p);
                let (d,t)=nearest_line(mouse,last,p);
                consider(PenPick::Edge(s,i,(j as f32-1.+t)/steps as f32,d),PEN_EDGE_DISTANCE);
                last=p;
            }
        }
    }
}

struct LegacyPenHit { data:Handle, spline:Handle, point:usize }
fn legacy_pen_select(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets,mouse:Vec2)
    ->Rna<(&'static str,Option<LegacyPenHit>)>
{
    let mut groups=Vec::new();
    let mut best=PEN_EDGE_DISTANCE;
    let mut hit=None;
    for (ob,data) in edit_objects(e,t,&[2])? {
        let Some(view)=Screen::of(e,t,ob)? else{continue;};
        let splines=e.collection_items(data,"splines")?;
        for (index,handle) in splines.into_iter().enumerate() {
            let s=e.legacy_edit_spline(handle)?;
            if let Some((i,side,d))=nearest_point(&view,&s,mouse,best,false) {
                best=d;hit=Some((groups.len(),index,i,side));
            }
            groups.push((ob,data,handle,s,view.handle_display!=2));
        }
    }
    let extend=boolean(a,"extend",false)?;
    let deselect=boolean(a,"deselect",false)?;
    let toggle=boolean(a,"toggle",false)?;
    let clear=!extend&&!deselect&&!toggle && (hit.is_some()||boolean(a,"deselect_all",false)?);
    let was=hit.is_some_and(|(n,_,i,h)|groups[n].3.points[i].selection[h]);
    if was&&boolean(a,"select_passthrough",false)?{return Ok(("PASS_THROUGH",None));}
    let picked=hit.map(|(n,_,point,_)|LegacyPenHit{data:groups[n].1,spline:groups[n].2,point});
    if let Some((n,s,i,_))=hit {
        let (ob,data,_,_,_)=&groups[n];
        if !deselect || toggle && !was {
            e.legacy_curve_set_active_point(*data,s as i64,i as i64)?;
            if e.active_object()!=Some(*ob){
                let selected=e.selected_objects()?;
                e.select(&selected,Some(*ob))?;
            }
        }
    }
    for (n,(_,data,handle,mut s,use_handles)) in groups.into_iter().enumerate(){
        let mut changed=false;
        if clear {
            for p in s.points.iter_mut().filter(|p|p.selected()){p.select(false);changed=true;}
        }
        if let Some((_,_,i,side))=hit.filter(|(group,_,_,_)|*group==n){
            let selected=if toggle {!was}else{!deselect};
            let p=&mut s.points[i];
            let old=p.selection;
            if s.kind==1 && use_handles {p.selection[side]=selected;}else{p.select(selected);}
            changed|=p.selection!=old;
        }
        if changed {e.legacy_write_edit_spline(data,Some(handle),&s,false)?;}
    }
    Ok((if hit.is_some()||clear {FINISHED}else{CANCELLED},picked))
}

fn clear_modern_selection(e:&mut NativeEngine,data:Handle)->Rna<()> {
    let per=e.value(data)?.int("selection_domain")==4;
    let n=if per{e.curves_curve_count(data)?}else{e.curves_point_count(data)?};
    let bezier=!per && e.curves_int_attribute(data,"curve_type","CURVE",0)?.contains(&2);
    for name in if bezier {&SEL[..]}else{&SEL[1..2]} {e.curves_bool_attribute_set(data,name,per,vec![0;n])?;}
    Ok(())
}

pub(super) fn pen(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets,modern:bool)->Rna<&'static str> {
    let Some((mouse,end))=event(t).filter(|_|t.invoked()) else { return Ok("PASS_THROUGH"); };
    let mut motion=pen_motion(t,mouse,end);
    if !modern {
        let threshold=t.member_value("event").and_then(|v|v.get("drag_threshold")).and_then(Value::as_f64)
            .filter(|v|v.is_finite()&&*v>=0.).unwrap_or(3.) as f32;
        let drag=motion.iter().position(|m|(m.to-mouse).abs().max_element()>threshold);
        if let Some(start)=drag {motion.drain(..start);}else{motion.clear();}
        if boolean(a,"select_point",false)?
            && !["extrude_point","delete_point","insert_point","move_point","move_segment","toggle_vector"]
                .iter().try_fold(false,|set,key|boolean(a,key,false).map(|value|set||value))?
            && choice(a,"close_spline_method","OFF",&["OFF","ON_PRESS","ON_CLICK"])?=="OFF"
        {
            let (status,_)=legacy_pen_select(e,a,t,end)?;
            return Ok(if status==CANCELLED{FINISHED}else{status});
        }
        let deleting=boolean(a,"delete_point",false)?;
        if deleting && drag.is_none()
            && let (_,Some(hit))=legacy_pen_select(e,&Map::new(),t,end)?
        {
            let LegacyPenHit{data,spline,point}=hit;
            let mut value=e.legacy_edit_spline(spline)?;
            e.legacy_curve_fit_removed_span(data,&mut value,point,1)?;
            value.points.remove(point);
            value.size[0]=value.points.len();
            if value.points.is_empty(){e.legacy_spline_remove(data,spline)?;}
            else{e.legacy_write_edit_spline(data,Some(spline),&value,true)?;}
            let active=e.value(data)?.int("actnu");
            e.legacy_curve_set_active_point(data,active,-1)?;
            return Ok(FINISHED);
        }
        let Some((ob,data))=target(e,t)? else {return Ok(CANCELLED);};
        let Some(view)=Screen::of(e,t,ob)? else {return Ok(CANCELLED);};
        let handles=e.collection_items(data,"splines")?;
        let splines=handles.iter().map(|&h|e.legacy_edit_spline(h)).collect::<Rna<Vec<_>>>()?;
        let pixel=pen_pixel_size(t);
        let hit=legacy_pen_pick(&view,&splines,mouse,pixel);
        if deleting {
            let mut args=a.clone();
            args.remove("delete_point");
            return pen_target(e,&args,t,false,data,view,splines,handles,mouse,&motion,hit);
        }
        return pen_target(e,a,t,false,data,view,splines,handles,mouse,&motion,hit);
    }
    let objects=edit_objects(e,t,&[27])?;
    let active=t.active(e);
    let active_to_world=active.map(|h|e.object_world_matrix(h)).transpose()?
        .map_or(Mat4::IDENTITY,|m|Mat4::from_cols_array(&m));
    let pixel=pen_pixel_size(t);
    let mut active_index=None;
    let mut groups=Vec::with_capacity(objects.len());
    let mut hit:Option<(usize,PenPick)>=None;
    for (object,data) in objects {
        let Some(view)=Screen::of(e,t,object)? else {continue;};
        let splines=modern_splines(e,data)?;
        if active==Some(object) {active_index=Some(groups.len());}
        modern_pen_picks(&view,active_to_world,&splines,mouse,pixel,groups.len(),&mut hit);
        groups.push((data,view,splines));
    }
    let extrude=boolean(a,"extrude_point",false)?;
    let segment=boolean(a,"insert_point",false)? || boolean(a,"move_segment",false)?;
    let only_extrude=extrude && !boolean(a,"move_segment",false)?
        && !boolean(a,"select_point",false)? && !boolean(a,"move_point",false)?;
    let edge_operation=segment && matches!(hit,Some((_,PenPick::Edge(..))));
    if extrude && (hit.is_none() || only_extrude && !edge_operation) {
        let handle=if choice(a,"extrude_handle","VECTOR",&["VECTOR","AUTO"])?=="VECTOR"{2}else{1};
        let radius=number(a,"size",0.01,0.,f64::from(f32::MAX))?*0.5;
        let mut count=0;
        let mut center=Vec2::ZERO;
        let mut any=false;
        for (_,view,splines) in &groups {
            for p in endpoint_positions(splines) {
                any=true;
                center+=modern_pen_project(view,active_to_world,p);
                count+=1;
            }
        }
        let center=if count==0 {mouse}else{center/count as f32};
        return e.transaction(|e|{
            if any {
                for (data,view,mut splines) in groups {
                    let mut edits=Vec::new();
                    if extrude_modern_endpoints(&mut splines,&view,mouse,center,handle,radius,&mut edits).is_some() {
                        for s in splines.iter_mut().filter(|s|s.kind==1 && !s.points.is_empty()) {
                            let last=s.points.len()-1;
                            if s.points[0].selection==[true,false,false] {move_pen_point(&view,s,0,0,&motion,true,true);}
                            if s.points[last].selection==[false,false,true] {move_pen_point(&view,s,last,2,&motion,true,true);}
                            update_auto_handles(s);
                        }
                        write_modern_pen(e,data,&splines,&edits,false)?;
                    }else{clear_modern_selection(e,data)?;}
                }
                Ok(FINISHED)
            }else if let Some(i)=active_index {
                let (data,view,splines)=groups.swap_remove(i);
                let result=pen_target(e,a,t,true,data,view,splines,Vec::new(),mouse,&motion,None)?;
                if result==FINISHED {
                    for (data,_,_) in groups {clear_modern_selection(e,data)?;}
                }
                Ok(result)
            }else{Ok(CANCELLED)}
        });
    }
    if let Some((index,hit))=hit {
        let (data,view,splines)=groups.swap_remove(index);
        let val=t.member_value("event").and_then(|v|v.get("value")).and_then(Value::as_str);
        let clear=matches!(hit,PenPick::Point(..)) && !boolean(a,"delete_point",false)?
            && !matches!(val,Some("DOUBLE_CLICK"|"DBL_CLICK"));
        e.transaction(|e|{
            let result=pen_target(e,a,t,true,data,view,splines,Vec::new(),mouse,&motion,Some(hit))?;
            if clear && result==FINISHED {
                for (data,_,_) in groups {clear_modern_selection(e,data)?;}
            }
            Ok(result)
        })
    }else if boolean(a,"select_point",false)? && boolean(a,"deselect_all",false)? {
        for (data,_,_) in groups {clear_modern_selection(e,data)?;}
        Ok(FINISHED)
    }else{Ok(CANCELLED)}
}

fn pen_target(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets,modern:bool,data:Handle,view:Screen,
    mut splines:Vec<LegacyEditSpline>,handles:Vec<Handle>,mouse:Vec2,motion:&[Motion],pick:Option<PenPick>)->Rna<&'static str> {
    let options=|key,default|boolean(a,key,default);
    let delete=options("delete_point",false)?;
    let move_point=options("move_point",false)?;
    let move_segment=options("move_segment",false)?;
    let insert=options("insert_point",false)?;
    let select=options("select_point",false)?;
    let extrude=options("extrude_point",false)?;
    let cycle=options("cycle_handle_type",false)?;
    let vector=!modern && options("toggle_vector",false)?;
    let close_method=if !modern && options("close_spline",true)?{
        choice(a,"close_spline_method","OFF",&["OFF","ON_PRESS","ON_CLICK"])?
    }else{"OFF"};
    let handle=if choice(a,"extrude_handle","VECTOR",&["VECTOR","AUTO"])?=="VECTOR"{2}else{1};
    let radius=if modern {number(a,"size",0.01,0.,f64::from(f32::MAX))?*0.5}else{1.};
    let hit=match pick {Some(PenPick::Point(s,i,h,d))=>Some((s,i,h,d)),_=>None};
    let edge=match pick {Some(PenPick::Edge(s,i,f,d))=>Some((s,i,f,d)),_=>None};
    let mut changed=std::collections::BTreeSet::new();
    let mut edits=Vec::new();
    let mut added=false;
    let mut first_active=false;
    let output;
    if let Some((s,i,side,_))=hit {
        output=s;
        if modern {
            let double_click=matches!(t.member_value("event").and_then(|v|v.get("value")).and_then(Value::as_str),
                Some("DOUBLE_CLICK"|"DBL_CLICK"));
            if double_click && cycle && splines[s].kind==1 {
                let p=&mut splines[s].points[i];
                p.handle_types=[(p.handle_types[1]+1)%4;2];
            }
            if delete {
                edits.push((s,PointEdit::Drop(i)));
                splines[s].points.remove(i);
            } else {
                let points=&splines[s].points;
                if (i==0 && points.last().is_some_and(|p|p.selected()))
                    || (i+1==points.len() && points[0].selected()) {
                    splines[s].flags[0]|=1;
                }
                if !double_click {
                    for p in splines.iter_mut().flat_map(|s|&mut s.points) {p.select(false);}
                }
                if select {splines[s].points[i].selection[side]=true;}
                if move_point {
                    for spline in &mut splines {
                        for k in 0..spline.points.len() {
                            let p=spline.points[k];
                            if !p.selected() {continue;}
                            let side=if spline.kind!=1 || !(p.selection[0]||p.selection[2]) {1}
                                else if p.selection[0] {0}else{2};
                            move_pen_point(&view,spline,k,side,motion,true,false);
                        }
                        update_auto_handles(spline);
                    }
                }
            }
        } else if delete {
            edits.push((s,PointEdit::Drop(i)));
            splines[s].points.remove(i);
        } else {
            let mut selected=splines.iter().enumerate().flat_map(|(j,spline)|
                spline.points.iter().enumerate().filter(|(_,p)|p.selected()).map(move |(k,_)|(j,k,spline.kind==1)));
            let single=selected.next().filter(|_|selected.next().is_none());
            drop(selected);
            let selection_made=move_point && (single.is_some_and(|(_,_,bezier)|bezier)
                || !splines[s].points[i].selection[side]);
            if selection_made {
                for (j,spline) in splines.iter_mut().enumerate() {
                    for p in &mut spline.points {p.select(false);}
                    changed.insert(j);
                }
                splines[s].points[i].selection[side]=true;
            }
            let end=motion.last().map_or(mouse,|m|m.to);
            let release=event(t).map_or(end,|(_,end)|end);
            let pixel=pen_pixel_size(t);
            let release_hit=||legacy_pen_pick(&view,&splines,release,pixel);
            let closing=match close_method {
                "ON_PRESS"=>Some((s,i)),
                "ON_CLICK" if motion.is_empty()=>match release_hit() {
                    Some(PenPick::Point(j,k,_,_))=>Some((j,k)),_=>None,
                },
                _=>None,
            };
            let mut acted=false;
            if let (Some((j,k)),Some((only,l,_)))=(closing,single) && j==only
                && splines[j].flags[0]&1==0 && splines[j].points.len()>1 {
                let last=splines[j].points.len()-1;
                if (k==0 && l==last)||(k==last && l==0) {
                    splines[j].flags[0]|=1;
                    splines[j].points[k].select(true);
                    if close_method=="ON_PRESS" && splines[j].kind==1 && !motion.is_empty() {
                        move_pen_point(&view,&mut splines[j],k,side,motion,false,true);
                    }
                    changed.insert(j);
                    acted=true;
                }
            }
            if !acted && move_point && !motion.is_empty() {
                for (j,spline) in splines.iter_mut().enumerate() {
                    for k in 0..spline.points.len() {
                        let p=spline.points[k];
                        if !p.selected() {continue;}
                        let side=if spline.kind!=1 || p.selection[1] {1}
                            else if p.selection[0] {0}else{2};
                        move_pen_point(&view,spline,k,side,motion,false,false);
                        changed.insert(j);
                    }
                }
                acted=true;
            }
            if !acted && vector {
                if let Some(PenPick::Point(j,k,side,_))=legacy_pen_pick(&view,&splines,release,pixel)
                    && splines[j].kind==1 && (side!=1||cycle) {
                    let p=&mut splines[j].points[k];
                    if side==1 {p.handle_types=[(p.handle_types[0]+1)%4;2];}
                    else if p.handle_types[side/2]==2 {p.handle_types=[1;2];}
                    else {
                        p.handle_types[side/2]=2;
                        if p.handle_types[1-side/2]!=2 {p.handle_types[1-side/2]=0;}
                    }
                    update_auto_handles(&mut splines[j]);
                    changed.insert(j);
                    acted=true;
                }
            }
            if !acted && !selection_made && select {
                return e.transaction(|e| {
                    legacy_pen_select(e,a,t,release)?;
                    Ok(FINISHED)
                });
            }
        }
    } else if let Some((s,i,f,_))=edge.filter(|_|insert||move_segment) {
        output=s;
        let spline=&mut splines[s];
        let j=(i+1)%spline.points.len();
        let moved=motion.iter().any(|m|m.from!=m.to);
        if insert && (modern || !move_segment || !moved) {
            let p=split(spline,i,f);
            for q in &mut spline.points {q.select(false);}
            spline.points.insert(i+1,p);
            edits.push((s,PointEdit::Insert(i+1,i,j,f)));
            if modern && move_segment && moved{
                move_pen_segment(&view,spline,i,i+1,f,&motion,true);
            }else if !modern && !move_segment && moved && spline.kind==1{
                move_pen_point(&view,spline,i+1,2,&motion,false,true);
            }
        } else if move_segment && moved {
            move_pen_segment(&view,spline,i,j,f,&motion,modern);
        } else if !modern && extrude && !moved {
            let (s,_)=extrude_legacy_endpoints(&mut splines,&view,event(t).map_or(mouse,|(_,p)|p),
                e.value(data)?.int("flag")&1==0,handle,&mut changed);
            if let Some(s)=s {changed.insert(s);}
        } else {return Ok(if modern {CANCELLED}else{FINISHED});}
    } else if extrude {
        let extruded=if modern {None}else {
            let use_plane=e.value(data)?.int("flag")&1==0;
            let (s,first)=extrude_legacy_endpoints(&mut splines,&view,mouse,use_plane,handle,&mut changed);
            first_active=first;
            s
        };
        if let Some(s)=extruded {
            output=s;
            for spline in splines.iter_mut().filter(|s|s.kind==1) {
                let len=spline.points.len();
                if len==0 {continue;}
                if spline.points[0].selection==[true,false,false] {
                    move_pen_point(&view,spline,0,0,&motion,modern,true);
                }
                if spline.points[len-1].selection==[false,false,true] {
                    move_pen_point(&view,spline,len-1,2,&motion,modern,true);
                }
                if modern {update_auto_handles(spline);}
            }
        } else {
            output=splines.len();
            if modern {
                for p in splines.iter_mut().flat_map(|s|&mut s.points) {p.select(false);}
            }
            let mut p=new_point(if modern {view.at_depth(mouse,Vec3::ZERO)} else {
                view.plane(mouse).unwrap_or_else(||view.at_depth(mouse,Vec3::ZERO))
            },handle,radius);
            p.selection=[false,false,true];
            let mut v=LegacyEditSpline{kind:1,size:[1,1],flags:[0,0],order:[4,1],resolution:[12,1],material:0,smooth:true,points:vec![p]};
            move_pen_point(&view,&mut v,0,2,&motion,modern,true);
            splines.push(v);
            added=true;
        }
    } else if select && options("deselect_all",false)? {
        if modern {
            let per=e.value(data)?.int("selection_domain")==4;
            let n=if per{e.curves_curve_count(data)?}else{e.curves_point_count(data)?};
            for name in if per {&SEL[1..2]}else{&SEL[..]} {e.curves_bool_attribute_set(data,name,per,vec![0;n])?;}
        } else {
            for (h,s) in handles.into_iter().zip(&mut splines) {
                for p in &mut s.points{p.select(false);}
                e.legacy_write_edit_spline(data,Some(h),s,false)?;
            }
        }
        return Ok(FINISHED);
    } else {return Ok(CANCELLED);}
    changed.insert(output);
    let s=&mut splines[output];
    s.size[0]=s.points.len();
    if modern {update_auto_handles(s);}
    if modern {
        write_modern_pen(e,data,&splines,&edits,added)?;
    } else {
        for i in changed {
            let handle=handles.get(i).copied();
            let s=&splines[i];
            if s.points.is_empty() {
                if let Some(h)=handle { e.legacy_spline_remove(data,h)?; }
            } else {
                e.legacy_write_edit_spline(data,handle,s,true)?;
            }
        }
        let points=&splines[output].points;
        let active=if first_active {points.iter().position(|p|p.selected())}else{points.iter().rposition(|p|p.selected())};
        if let Some(i)=active {
            e.legacy_curve_set_active_point(data,output as i64,i as i64)?;
        }
    }
    Ok(FINISHED)
}

fn write_modern_pen(e:&mut NativeEngine,data:Handle,splines:&[LegacyEditSpline],edits:&[(usize,PointEdit)],added:bool)->Rna<()> {
    if added {
        e.api_curves_edit(data,"add",&[1],None)?;
        e.api_curves_set_types(data,2,Some(&[splines.len()-1]))?;
    } else if !edits.is_empty() {
        let offsets=e.api_curves_offsets(data)?;
        let mut maps=Vec::with_capacity(offsets.len()-1);
        let mut edits=edits.iter().peekable();
        for i in 0..offsets.len()-1 {
            let offset=offsets[i];
            let mut points=(offset..offsets[i+1]).map(|p|(p,p,0.)).collect::<Vec<_>>();
            while let Some((_,edit))=edits.next_if(|(curve,_)| *curve==i) {
                match *edit {
                    PointEdit::Drop(j)=>{points.remove(j);}
                    PointEdit::Insert(j,a,b,f)=>points.insert(j,(offset+a,offset+b,f)),
                }
            }
            if !points.is_empty(){maps.push((i,points,false));}
        }
        e.curves_copy_point_map(data,&maps)?;
    }
    let rows=splines.iter().filter(|s|!s.points.is_empty());
    let cyclic=rows.clone().map(|s|u8::from(s.flags[0]&1!=0)).collect::<Vec<_>>();
    if cyclic!=e.curves_int_attribute(data,"cyclic","CURVE",0)? {
        e.curves_bool_attribute_set(data,"cyclic",true,cyclic)?;
    }
    for (i,name) in CO.into_iter().enumerate() {
        let points=rows.clone().flat_map(|s|s.points.iter().flat_map(move|p|match i{0=>p.handles[0],1=>p.co,_=>p.handles[1]}.to_array())).collect::<Vec<_>>();
        e.curves_attribute_set_floats(data,name,"POINT",3,&points)?;
    }
    for (i,name) in ["handle_type_left","handle_type_right"].into_iter().enumerate() {
        e.curves_attribute_set_i8(data,name,false,rows.clone().flat_map(|s|s.points.iter().map(move|p|p.handle_types[i] as u8)).collect())?;
    }
    let per=e.value(data)?.int("selection_domain")==4;
    for (i,name) in SEL.into_iter().enumerate() {
        if per && i!=1 {continue;}
        let column=if per {rows.clone().map(|s|u8::from(s.points.iter().any(|p|p.selected()))).collect()}
            else {rows.clone().flat_map(|s|s.points.iter().map(move|p|u8::from(p.selection[i]))).collect()};
        e.curves_bool_attribute_set(data,name,per,column)?;
    }
    if added || edits.iter().any(|(_,op)|matches!(op,PointEdit::Insert(..))) {
        let radius=rows.clone().flat_map(|s|s.points.iter().map(|p|p.radius)).collect::<Vec<_>>();
        e.curves_attribute_set_floats(data,"radius","POINT",1,&radius)?;
    }
    Ok(())
}

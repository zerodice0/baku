use super::*;
use super::primitive::{Placement,unified};
use super::stroke::{encode,material,next_fill_id,samples,use_vertex_color};
use ba_blend::grease_pencil::{self as gp,AttrType};
use ba_core::dom::GpVectorGeometry;
use glam::{IVec2,Vec2,Vec3};
use std::collections::{BTreeMap,VecDeque};

pub(super) fn crossing(a:Vec2,b:Vec2,c:Vec2,d:Vec2)->Option<(f32,f32)>{
    let x=b-a;let y=d-c;let det=x.perp_dot(y);
    if det.abs()<=f32::EPSILON {return None;}
    let t=(c-a).perp_dot(y)/det;let u=(c-a).perp_dot(x)/det;
    (t>=0. && t<=1. && u>=0. && u<=1.).then_some((t,u))
}
fn carver_crossing(a:Vec2,b:Vec2,c:Vec2,d:Vec2)->Option<f32>{
    let (a,b,c,d)=(a.as_dvec2(),b.as_dvec2(),c.as_dvec2(),d.as_dvec2());
    let x=b-a;let y=d-c;let det=x.perp_dot(y);
    if det==0. {return None;}
    let t=(c-a).perp_dot(y)/det;let u=(c-a).perp_dot(x)/det;
    ((0. ..=1.).contains(&t)&&(0. ..=1.).contains(&u)).then_some(t as f32)
}
fn contains(p:Vec2,path:&[Vec2])->bool{
    path.iter().zip(path.iter().cycle().skip(1)).fold(false,|inside,(&a,&b)|{
        inside ^ ((a.y>p.y)!=(b.y>p.y) && p.x<(b.x-a.x)*(p.y-a.y)/(b.y-a.y)+a.x)
    })
}
fn draw_path(e:&NativeEngine,view:super::super::viewport::Viewport,drawing:Handle,world:glam::Mat4,
             deformed:Option<&[Vec3]>)->Rna<Vec<Option<Vec2>>>{
    let d=e.value(drawing)?;
    let attr=gp::attr(d,gp::GEOMETRY,"position");
    let points=gp::counts(d).ok_or_else(||ShimError::value("invalid drawing"))?.0;
    Ok((0..points).map(|i|deformed.and_then(|p|p.get(i).copied())
        .or_else(||attr.and_then(|a|a.float::<3>(i)).map(Vec3::from_array))
        .and_then(|p|view.project(world.transform_point3(p)))).collect())
}
fn mat_flags(e:&NativeEngine,object:Handle)->Rna<Vec<i64>> {
    Ok(e.material_slots(object)?.into_iter().map(|m|m.and_then(|h|e.value(h).ok()?.follow("gp_style")).map_or(0,|s|s.int("flag"))).collect())
}

pub(super) fn cut<const TRIM:bool>(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Reports)->Rna<&'static str> {
    let path=gesture::path(k)?;
    let mut polygon=if !path.is_empty(){path.into_iter().map(|[x,y]|Vec2::new(x as f32,y as f32)).collect::<Vec<_>>()}
        else if t.invoked(){samples(k,t)?.into_iter().map(|s|s.mouse).collect()}else{Vec::new()};
    if polygon.is_empty(){return Ok("PASS_THROUGH");}
    if polygon.len()<3{return Ok(CANCELLED);}
    if !TRIM {super::stroke::gaussian(&mut polygon,4,0.8,false,true,true);}
    let (object,data)=active(e,t)?;
    let scene=t.scene(e)?;
    let brush_flags=brush(e,t,"gp_paint").and_then(|h|e.value(h).ok()?.follow("gpencil_settings")).map_or(0,|g|g.int("flag"));
    let active_only=brush_flags&(1<<20)!=0;
    let keep_caps=brush_flags&(1<<19)!=0;
    let active=active_layer(e,t).ok();
    if active_only && active.is_none_or(|l|!e.gp_layer_editable(l).unwrap_or(false)){return Ok(CANCELLED);}
    let styles=mat_flags(e,object)?;
    for layer in e.gp_nodes(data,None,gp::LAYER)? {
        if (!active_only || Some(layer)==active) && e.gp_layer_editable(layer)? {e.gp_auto_key_draw(data,layer,scene,true,false)?;}
    }
    let deformed=e.gp_deformed_positions(object,data,scene)?;
    let view=gesture::view(e,t)?;
    for (layer,drawing) in e.gp_edit_drawings(data,scene,"EDIT")? {
        if active_only && Some(layer)!=active{continue;}
        let world=e.gp_layer_world(object,layer)?;
        // The cutter is placed in drawing space before the boolean projects
        // it back to the screen; each layer may have a different plane.
        let reprojection;
        let polygon=if TRIM { polygon.as_slice() } else {
            let placement=Placement::new(view,world,e.value(scene)?,settings(e,t)?,false)?;
            reprojection=polygon.iter().map(|&p| placement.at(p).map_or(p,|co| {
                view.project(world.transform_point3(co)).unwrap_or(Vec2::ZERO)
            })).collect::<Vec<_>>();
            &reprojection
        };
        let poly_edges=polygon.iter().copied().zip(polygon.iter().cycle().skip(1).copied()).collect::<Vec<_>>();
        let positions=deformed.get(&drawing.old()).map(Vec::as_slice);
        let mut projected=draw_path(e,view,drawing,world,positions)?;
        if !TRIM{
            let (lo,hi)=polygon.iter().fold((Vec2::splat(f32::INFINITY),Vec2::splat(f32::NEG_INFINITY)),|(lo,hi),&p|(lo.min(p),hi.max(p)));
            let d=e.value(drawing)?;
            let geom=e.gp_offsets(drawing)?;
            let ty=gp::attr(d,gp::GEOMETRY,"curve_type");
            let fill=gp::attr(d,gp::GEOMETRY,"fill_id");
            let mut groups=std::collections::HashSet::new();
            let mut curves=Vec::new();
            for (i,w) in geom.windows(2).enumerate(){
                if ty.and_then(|a|a.int(i))==Some(1){continue;}
                let (a,b)=projected[w[0]..w[1]].iter().flatten().fold((Vec2::splat(f32::INFINITY),Vec2::splat(f32::NEG_INFINITY)),
                    |(lo,hi),&p|(lo.min(p),hi.max(p)));
                if a.cmple(hi).all() && b.cmpge(lo).all(){
                    curves.push(i);
                    if let Some(id)=fill.and_then(|a|a.int(i)).filter(|&x|x!=0){groups.insert(id);}
                }
            }
            if !groups.is_empty(){
                curves.extend((0..geom.len()-1).filter(|&i|ty.and_then(|a|a.int(i))!=Some(1)
                    && fill.and_then(|a|a.int(i)).is_some_and(|id|groups.contains(&id))));
                curves.sort_unstable();curves.dedup();
            }
            if !curves.is_empty(){
                e.gp_resample_cut_curves(drawing,&curves)?;
                projected=draw_path(e,view,drawing,world,None)?;
            }
        }
        let projected=projected.as_slice();
        let d=e.value(drawing)?;
        let offsets=e.gp_offsets(drawing)?;
        let cyc=gp::attr(d,gp::GEOMETRY,"cyclic");let mat=gp::attr(d,gp::GEOMETRY,"material_index");
        let unlocked=e.value(layer)?.int("base.flag")&(1<<9)!=0;
        let visible=|c|styles.get(mat.and_then(|a|a.int(c)).unwrap_or(0) as usize).copied().unwrap_or_default();
        let edges=|c:usize|{
            let a=offsets[c];let b=offsets[c+1];let n=b-a;
            let cyclic=cyc.and_then(|a|a.int(c)).is_some_and(|x|x!=0);
            (0..if cyclic{n}else{n.saturating_sub(1)}).filter_map(move |i|Some((i,projected[a+i]?,projected[a+(i+1)%n]?)))
        };
        let mut cuts=Vec::new();
        for (i,row) in offsets.windows(2).enumerate(){
            let flags=visible(i);
            if flags&2!=0 || !unlocked&&flags&4!=0 {continue;}
            let n=row[1]-row[0];
            if n==0{continue;}
            if n==1{
                if projected[row[0]].is_some_and(|p|contains(p,polygon)){cuts.push((i,Vec::new()));}
                continue;
            }
            let closed=cyc.and_then(|a|a.int(i)).is_some_and(|x|x!=0);
            let end=(if closed{n}else{n-1}) as f32;
            let mut breaks = if TRIM && closed { Vec::new() } else { vec![0., end] };
            let all=|| (0..offsets.len()-1).filter(|&j|visible(j)&2==0).flat_map(|j|edges(j).map(move |(k,a,b)|(j,k,a,b)));
            for (k,a,b) in edges(i) {
                if TRIM {
                    for (j,l,c,d) in all() {
                        if i==j && (k.abs_diff(l)<=1 || closed && k.abs_diff(l)==n-1){continue;}
                        if let Some((t,_))=crossing(a,b,c,d) {
                            let q = k as f32 + t;
                            breaks.push(if closed && q == end { 0. } else { q });
                        }
                    }
                }else{
                    for &(c,d) in &poly_edges {if let Some(t)=carver_crossing(a,b,c,d){breaks.push(k as f32+t);}}
                }
            }
            breaks.sort_unstable_by(f32::total_cmp);
            breaks.dedup_by(|a,b|(*a-*b).abs()<1e-5);
            if TRIM && closed {
                // A segment that crosses index zero is one lasso hit, not two.
                if breaks.is_empty() { breaks.push(0.); }
                breaks.push(breaks[0] + end);
            }
            let sample=|q:f32| {
                let k=q.floor() as usize;
                let a=projected[row[0]+k%n]?;
                let b=projected[row[0]+(k+1)%n]?;
                Some(a.lerp(b,q.fract()))
            };
            let mut pieces=Vec::<[f32;2]>::new();
            for w in breaks.windows(2){
                let discard=if TRIM {
                    let mut hit=false;
                    for k in w[0].floor() as usize..w[1].ceil() as usize {
                        let a=sample(w[0].max(k as f32));let b=sample(w[1].min((k+1) as f32));
                        if let (Some(a),Some(b))=(a,b) {
                            hit|=contains(a,polygon)||contains(b,polygon)||poly_edges.iter().any(|&(c,d)|crossing(a,b,c,d).is_some());
                        }
                        if hit{break;}
                    }
                    hit
                }else{sample((w[0]+w[1])*0.5).is_some_and(|p|contains(p,polygon))};
                if !discard {
                    if let Some(last)=pieces.last_mut() && last[1]==w[0] {last[1]=w[1];}
                    else {pieces.push([w[0],w[1]]);}
                }
            }
            let start = breaks[0];
            if pieces.as_slice() == [[start,*breaks.last().unwrap()]] { continue; }
            if closed && pieces.len()>1 && pieces[0][0]==start
                && pieces.last().is_some_and(|r|r[1]==*breaks.last().unwrap())
            {
                let first=pieces.remove(0)[1];
                pieces.last_mut().unwrap()[1]=first+end;
            }
            cuts.push((i,pieces));
        }
        e.gp_cut_polylines(drawing,&cuts,keep_caps)?;
        if !TRIM && e.gp_offsets(drawing)?.len() > 1
            && gp::attr(e.value(drawing)?,gp::GEOMETRY,"fill_id").is_none()
        {
            e.gp_attribute_new(drawing,"fill_id","INT","CURVE")?;
        }
    }
    Ok(FINISHED)
}

fn clamp_pixel(p:Vec2,size:IVec2)->IVec2{p.as_ivec2().clamp(IVec2::ZERO,size-IVec2::ONE)}
fn index(p:IVec2,width:i32)->usize{(p.y*width+p.x) as usize}
fn mark_segment(mask:&mut [u8],size:IVec2,a:Vec2,b:Vec2){
    let d=b-a;
    let limit=(d.abs().max_element().ceil() as usize).min((size.x+size.y) as usize*2);
    for i in 0..=limit {
        let p=(a+d*(i as f32/limit.max(1) as f32)).round().as_ivec2();
        if p.cmpge(IVec2::ZERO).all()&&p.cmplt(size).all(){mask[index(p,size.x)]=1;}
    }
}
fn stamp_segment(mask:&mut [u8],size:IVec2,a:Vec2,b:Vec2,r:[f32;2]){
    let r=r.map(|r|r.max(0.5));
    let max=r[0].max(r[1]);
    if max<=0.5 {mark_segment(mask,size,a,b);return;}
    let inside=|p:IVec2|p.cmpge(IVec2::ZERO).all() && p.cmplt(size).all();
    let lo=clamp_pixel(a.min(b)-max,size);
    let hi=clamp_pixel(a.max(b)+max+Vec2::ONE,size);
    let d=b-a;let len2=d.length_squared();
    for y in lo.y..=hi.y{
        let slab=if d.y.abs()>1e-6 {
            let t0=(y as f32-max-a.y)/d.y;
            let t1=(y as f32+max-a.y)/d.y;
            let end=[t0.min(t1).clamp(0.,1.),t0.max(t1).clamp(0.,1.)].map(|t|d.x*t);
            ((a.x+end[0].min(end[1])-max).floor() as i32,(a.x+end[0].max(end[1])+max).ceil() as i32)
        }else{(lo.x,hi.x)};
        for x in slab.0.max(lo.x)..=slab.1.min(hi.x){
            let p=IVec2::new(x,y);
            let v=p.as_vec2()-a;
            let t=if len2>0.{(v.dot(d)/len2).clamp(0.,1.)}else{0.};
            let radius=r[0]+(r[1]-r[0])*t;
            if inside(p) && (v-d*t).length_squared()<=radius*radius{mask[index(p,size.x)]=1;}
        }
    }
}
const NEIGHBORS:[IVec2;8]=[IVec2::NEG_ONE,IVec2::NEG_Y,IVec2::new(1,-1),IVec2::X,IVec2::ONE,IVec2::Y,IVec2::new(-1,1),IVec2::NEG_X];
fn in_pixels(p:IVec2,size:IVec2)->bool {p.cmpge(IVec2::ZERO).all() && p.cmplt(size).all()}
fn flood(mask:&mut [u8],size:IVec2,seed:IVec2,invert:bool)->bool{
    let mut queue=VecDeque::new();
    for y in -2..=2{for x in -2..=2{
        if x*x+y*y<=4{
            let p=seed+IVec2::new(x,y);
            if in_pixels(p,size) && mask[index(p,size.x)]==0 {mask[index(p,size.x)]=2;queue.push_back(p);}
        }
    }}
    let mut hit=false;
    while let Some(p)=queue.pop_front(){
        hit=true;
        if !invert && (p.x==0 || p.y==0 || p.x+1==size.x || p.y+1==size.y){return false;}
        for axis in [IVec2::X,IVec2::Y] {
            let perpendicular=IVec2::new(axis.y,axis.x);
            let blocked=(-3..=3).filter(|&d|d!=0).any(|i|{
                let q=p+perpendicular*i;
                in_pixels(q,size) && mask[index(q,size.x)]==1
            });
            if blocked{continue;}
            for q in [p-axis,p+axis]{
                if in_pixels(q,size) && mask[index(q,size.x)]==0{
                    mask[index(q,size.x)]=2;
                    queue.push_back(q);
                }
            }
        }
    }
    if invert {for p in mask{*p=if *p==2{0}else{2};}}
    hit
}

fn morphology(mask:&mut [u8],size:IVec2,amount:i64){
    if amount==0{return;}
    let mut changed=Vec::new();
    let erode=amount<0;
    for _ in 0..amount.unsigned_abs().min(100){
        for (i,p) in mask.iter().enumerate(){
            if (*p==2)!=erode{continue;}
            let xy=IVec2::new(i as i32%size.x,i as i32/size.x);
            if NEIGHBORS.into_iter().any(|d|in_pixels(xy+d,size) && (mask[index(xy+d,size.x)]==2)!=erode){changed.push(i);}
        }
        if changed.is_empty(){break;}
        for i in changed.drain(..){mask[i]=if erode{0}else{2};}
    }
}
fn outlines(mask:&[u8],size:IVec2)->Vec<Vec<Vec2>>{
    let mut links=BTreeMap::<(i32,i32),Vec<(i32,i32)>>::new();
    let bounds=|p:IVec2|p.cmpge(IVec2::ZERO).all()&&p.cmplt(size).all();
    for (i,&v) in mask.iter().enumerate(){
        if v!=2{continue;}
        let p=IVec2::new(i as i32%size.x,i as i32/size.x);
        for (d,a,b) in [(-IVec2::Y,p,p+IVec2::X),(IVec2::X,p+IVec2::X,p+IVec2::ONE),
            (IVec2::Y,p+IVec2::ONE,p+IVec2::Y),(-IVec2::X,p+IVec2::Y,p)] {
            if !bounds(p+d)||mask[index(p+d,size.x)]!=2 {links.entry((a.x,a.y)).or_default().push((b.x,b.y));}
        }
    }
    let mut closed=Vec::new();
    while let Some((&first,_))=links.first_key_value(){
        let mut point=first;let mut contour=Vec::<Vec2>::new();
        while let Some(next)=links.get_mut(&point){
            let p=Vec2::new(point.0 as f32,point.1 as f32);
            if contour.len()>1 {
                let a=contour[contour.len()-2];let b=contour[contour.len()-1];
                if (p-b).perp_dot(b-a)==0. {contour.pop();}
            }
            contour.push(p);
            let end=next.pop().unwrap();if next.is_empty(){links.remove(&point);}
            point=end;if point==first{break;}
        }
        if point==first && contour.len()>2 {closed.push(contour);}
    }
    closed
}

pub(super) fn fill(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Reports)->Rna<&'static str> {
    if !t.invoked() && !k.contains_key("stroke"){return Ok("PASS_THROUGH");}
    let samples=samples(k,t)?;
    let Some(sample)=samples.last().copied() else{return Ok(CANCELLED);};
    let (object,data)=active(e,t)?;
    let Ok(layer)=active_layer(e,t) else{return Ok(CANCELLED);};
    if !e.gp_layer_editable(layer)?{return Ok(CANCELLED);}
    let scene=t.scene(e)?;
    let Some(b)=super::super::sculpt_paint::brush_assets::ensure_active(e,t)? else{return Ok(CANCELLED);};
    let b=e.value(b)?;
    let Some(p)=paint(e,t,"gp_paint") else{return Ok(CANCELLED);};
    let g=b.follow("gpencil_settings");
    let Some((material,slot))=material(e,object,g,reports)? else{return Ok(CANCELLED);};
    let view=gesture::view(e,t)?;
    let world=e.gp_layer_world(object,layer)?;
    let s=e.value(scene)?;let ts=settings(e,t)?;
    let placement=Placement::new(view,world,s,ts,false)?;
    let place=|p|placement.at_depth(e,None,p);
    let pixel=g.is_some_and(|g|g.int("fill_solver")==1);
    let flags=g.map_or(0,|g|g.int("flag"));
    let threshold=g.filter(|_|flags&64==0).map(|g|g.float("fill_threshold"));
    let styles=e.material_slots(object)?.into_iter().map(|m|m.and_then(|h|e.value(h).ok()?.follow("gp_style"))
        .map(|s|(s.int("flag"),s.floats::<4>("stroke_rgba")[3],s.floats::<4>("fill_rgba")[3]))).collect::<Vec<_>>();
    let frame=frame(e,t)?;
    let layer_mode=g.map_or(0,|g|g.int("fill_layer_mode"));
    let layers=e.gp_nodes(data,None,gp::LAYER)?;
    let active_nr=layers.iter().position(|&h|h==layer).unwrap_or(0);
    let mut target_frames=vec![frame];
    if ts.int("gpencil_flags")&1!=0 {
        let mut seen=std::collections::HashSet::from([frame]);
        for &l in &layers {
            target_frames.extend(gp::frames(e.value(l)?).filter(|f|f.flag&1!=0 && seen.insert(f.number)).map(|f|f.number));
        }
    }
    let autokey=ts.int("autokey_mode")&1!=0;
    let duplicate=ts.int("gpencil_flags")&2!=0;
    let scale=unified(p,b,1).float("unprojected_size")*0.5;
    let alpha=unified(p,b,2).float("alpha");
    let [r,gc,bc]=unified(p,b,8).floats::<3>("color");
    let fill_color=[r,gc,bc,g.map_or(0.,|g|g.float("vertex_factor"))];
    let vertex=use_vertex_color(ts,g);
    let back=ts.int("gpencil_flags")&4!=0;
    let gap=g.filter(|_|flags&(1<<22)!=0).map_or(0.,|g|g.float("fill_gap_factor"));
    let precision=g.map_or(1.,|g|g.float("fill_factor")).max(0.01);
    let reach=g.map_or(0.,|g|g.float("fill_extend_fac"));
    let extend_mode=g.map_or(0,|g|g.int("fill_extend_mode"));
    let dilate=g.map_or(0,|g|g.int("dilate_pixels"));
    let simplify=g.map_or(0,|g|g.int("fill_simplylvl"));
    let control=g.is_some_and(|g|g.int("fill_draw_mode")==2);
    let hardness=1.-g.map_or(1.,|g|g.float("hardness"));
    let invert=operator_bool(k,"invert",false)?!=g.is_some_and(|g|g.int("fill_direction")!=0);
    let hints=samples.iter().map(|s|s.mouse).collect::<Vec<_>>();
    let mut added=slot;
    let mut filled=false;
    for frame in target_frames {
    if !autokey && e.gp_frame_at(layer,frame)?.is_none(){continue;}
    let mut endpoints=Vec::new();
    let mut segments=Vec::new();
    let mut radii=Vec::new();
    let px=view.inverse_perspective.x_axis.truncate().length()*2./view.size.x;
    for (i,&l) in layers.iter().enumerate(){
        if l==layer && autokey && !duplicate && e.gp_frame_at(l,frame)?!=Some(frame){continue;}
        let only_guides=!match layer_mode {1=>i==active_nr,2=>i>active_nr,3=>i<active_nr,4=>i==active_nr+1,5=>i+1==active_nr,_=>true};
        if !gp::retain_layer(e.value(l)?,&Default::default()){continue;}
        let Some(key)=e.gp_frame_at(l,frame)? else{continue;};
        let Some(drawing)=e.gp_frame_drawing(l,key)? else{continue;};
        let layer_world=e.gp_layer_world(object,l)?;
        let d=e.value(drawing)?;
        let geometry=GpVectorGeometry::Authored(d);
        let offsets=geometry.offsets()?;
        let pos=geometry.attr("position");
        let a=|name|gp::attr(d,gp::GEOMETRY,name);
        let cycle=a("cyclic");let mat=a("material_index");let fill=a("fill_id");let hidden=a("hide_stroke");let guide=a(".is_fill_guide");
        let opacity=a("opacity");let fill_opacity=a("fill_opacity");let radius=a("radius");
        let scale=layer_world.transform_vector3(Vec3::splat(1./3f32.sqrt())).length();
        for (i,row) in offsets.windows(2).enumerate(){
            let Some((f,stroke_alpha,fill_alpha))=styles.get(mat.and_then(|a|a.int(i)).unwrap_or(0) as usize).copied().flatten() else{continue;};
            if f&2!=0 || only_guides && !guide.and_then(|a|a.int(i)).is_some_and(|v|v!=0) || row[1]-row[0]<2{continue;}
            let filled=fill.and_then(|a|a.int(i)).is_some_and(|x|x!=0);
            if filled && hidden.and_then(|a|a.int(i)).is_some_and(|x|x!=0) && threshold.is_some_and(|t|
                fill_alpha*fill_opacity.and_then(|a|a.float::<1>(i)).map_or(1.,|a|a[0])<t){continue;}
            let opacity_at=|j|opacity.and_then(|a|a.float::<1>(j)).map_or(1.,|a|a[0]);
            let cyclic=filled || cycle.and_then(|a|a.int(i)).is_some_and(|x|x!=0);
            let mut first=None;
            let mut last=None;
            let mut first_sample=true;
            let mut overflow=false;
            let radius_at=|j|radius.and_then(|a|a.float::<1>(j)).map_or(0.01,|a|a[0]);
            let mut append=|p:Vec3,alpha:f32,radius:f32|{
                let world=layer_world.transform_point3(p);
                let next=if !filled && threshold.is_some_and(|t|stroke_alpha*alpha<t){None}
                    else{view.project(world).filter(|p|p.is_finite()).map(|p|{
                        let r=if pixel && !control{0.5*radius*scale/(px*view.clip(world).w.abs()).max(1e-6)}else{0.};
                        (p,r)
                    })};
                if first_sample{first=next;first_sample=false;}
                if let (Some((a,ra)),Some((b,rb)))=(last,next){
                    if segments.len()<gp::MAX_POINTS{
                        segments.push([a,b]);
                        if pixel{radii.push([ra,rb]);}
                    }else{overflow=true;}
                }
                last=next;
            };
            if !geometry.sample(i,&offsets,|p,weights|{
                let alpha=if !filled && threshold.is_some() {weights.iter().map(|&(j,w)|opacity_at(row[0]+j)*w).sum()}else{1.};
                let r=if pixel && !control{weights.iter().map(|&(j,w)|radius_at(row[0]+j)*w).sum()}else{0.};
                append(p,alpha,r);
            }){
                for j in row[0]..row[1]{if let Some(v)=pos.and_then(|a|a.float(j)){append(Vec3::from_array(v),opacity_at(j),radius_at(j));}}
            }
            if overflow{return Err(ShimError::range("Grease Pencil fill boundary size"));}
            if let (Some((a,ra)),Some((b,rb)))=(first,last){
                if cyclic{
                    segments.push([b,a]);
                    if pixel{radii.push([rb,ra]);}
                }else if pixel && reach>0.{
                    for (j,k) in [(row[0],row[0]+1),(row[1]-1,row[1]-2)]{
                        let point=|i|pos.and_then(|a|a.float::<3>(i)).map(|p|layer_world.transform_point3(Vec3::from_array(p)));
                        if let (Some(p),Some(q))=(point(j),point(k)) && let (Some(a),Some(b))=(view.project(p),view.project(p+(p-q).normalize_or_zero()*reach/2000.)){
                            endpoints.push([a,b]);
                        }
                    }
                }
            }
        }
    }
    let contours=if !pixel {
        NativeEngine::gp_fill_contours(&segments,&hints,invert,gap)?
    }else{
        if segments.is_empty(){continue;}
        let size=(view.size*precision).as_ivec2().max(IVec2::splat(128));
        let count=(size.x as usize).checked_mul(size.y as usize).filter(|&n|n<=8*gp::MAX_POINTS)
            .ok_or_else(||ShimError::range("fill projection size"))?;
        let (lo,hi)=segments.iter().zip(&radii).fold((sample.mouse,sample.mouse),|(lo,hi),(p,r)|{
            (lo.min(p[0]-r[0]).min(p[1]-r[1]),hi.max(p[0]+r[0]).max(p[1]+r[1]))
        });
        let zoom=((hi-lo+40.)/view.size).max_element().clamp(0.2,5.);
        let origin=(lo+hi-view.size*zoom)*0.5;
        let factor=precision/zoom;
        let xy=|p:Vec2|(p-origin)*factor;
        let mut mask=vec![0;count];
        for (&[a,b],r) in segments.iter().zip(radii){stamp_segment(&mut mask,size,xy(a),xy(b),r.map(|v|v*factor));}
        for [a,b] in endpoints{
            if extend_mode==0{
                let end=if flags&(1<<18)!=0 {
                    segments.iter().filter_map(|&[p,q]|crossing(a,b,p,q)).map(|(t,_)|t).filter(|&t|t>1e-5).fold(1.,f32::min)
                }else{1.};
                mark_segment(&mut mask,size,xy(a),xy(a.lerp(b,end)));
            }else{
                let r=a.distance(b);
                let mut prev=a+Vec2::X*r;
                for i in 1..=32{
                    let q=a+Vec2::from_angle(std::f32::consts::TAU*i as f32/32.)*r;
                    mark_segment(&mut mask,size,xy(prev),xy(q));
                    prev=q;
                }
            }
        }
        let seed=clamp_pixel(xy(sample.mouse),size);
        if !flood(&mut mask,size,seed,invert){continue;}
        morphology(&mut mask,size,dilate);
        outlines(&mask,size).into_iter().filter(|p|!invert || p.iter().all(|p|p.x>0. && p.y>0. && p.x<size.x as f32 && p.y<size.y as f32))
            .map(|mut p|{for q in &mut p{*q=*q/factor+origin;}p}).collect()
    };
    if contours.is_empty(){continue;}
    let place=|p|placement.at_depth(e,None,p);
    let mut shapes=Vec::with_capacity(contours.len());
    for outline in contours {
        let mut p=outline.into_iter().map(place).collect::<Rna<Vec<_>>>()?;
        if pixel {
            super::stroke::gaussian(&mut p,20,1.,true,false,true);
            if simplify>0{
                let step=1usize<<simplify.min(10) as usize;
                if p.len()>=step*3{p=p.into_iter().step_by(step).collect();}
            }
        }
        let transform=placement.texture(sample.mouse,&p,place)?;
        shapes.push((p,transform));
    }
    let Some(d)=e.gp_auto_key_draw_at(data,layer,scene,frame,false,false)? else{continue;};
    if let Some(m)=added.take(){e.gp_append_object_materials(object,data,&[m],false)?;}
    if flags&(1<<21)!=0{
        let guide=gp::attr(e.value(d)?,gp::GEOMETRY,".is_fill_guide");
        let drop=(0..e.gp_offsets(d)?.len().saturating_sub(1)).filter(|&i|guide.and_then(|a|a.int(i)).is_some_and(|v|v!=0)).collect::<Vec<_>>();
        if !drop.is_empty(){e.gp_strokes(d,"remove",&[],Some(&drop))?;e.gp_attribute_remove(d,".is_fill_guide")?;}
    }
    let fill_id=next_fill_id(e.value(d)?)?;
    for (points,(turn,offset,uv)) in shapes {
        let n=points.len();
        let p=|name,ty,bytes|(name,AttrType(ty),0,n,bytes);
        let c=|name,ty,bytes|(name,AttrType(ty),4,1,bytes);
        let mut columns=vec![p("position",7,encode(points.into_iter().flat_map(|v|v.to_array()))),p("radius",5,encode(std::iter::repeat_n(scale,n))),
            p("opacity",5,encode(std::iter::repeat_n(alpha,n))),c("curve_type",1,vec![1]),c("cyclic",0,vec![1]),c("hide_stroke",0,vec![1]),
            c("material_index",3,material.to_le_bytes().to_vec()),c("fill_id",3,fill_id.to_le_bytes().to_vec()),c("fill_opacity",5,encode([alpha])),
            c("uv_rotation",5,encode([turn])),c("uv_translation",6,encode(offset.to_array())),c("uv_scale",6,encode(uv.to_array())),
            c("softness",5,encode([hardness]))];
        if vertex{columns.push(c("fill_color",10,encode(fill_color)));}
        e.gp_insert_stroke_columns(d,n,back,&columns)?;
        filled=true;
    }
    }
    if filled{Ok(FINISHED)}else{reports.push("Unable to fill unclosed area".into());Ok(CANCELLED)}
}

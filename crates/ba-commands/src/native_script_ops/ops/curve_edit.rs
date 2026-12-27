//! Editorial operations on the legacy Curve and Surface spline datablocks.
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, count, number};
use super::armature_edit::{CANCELLED, FINISHED, boolean, nested, reject_extra, translation};
use super::blender_random::{BlenderRandom, seed};
use ba_core::dom::{LegacyEditPoint as Point, LegacyEditSpline as Spline};
use glam::Vec3;
use serde_json::json;

fn target(e:&NativeEngine,t:&Targets)->Rna<(Handle,Handle)> {
    let object=t.active(e).ok_or_else(||ShimError::invalid("no active curve"))?;
    let data=e.ptr(object,"data")?.ok_or_else(||ShimError::invalid("no active curve datablock"))?;
    Ok((object,data))
}
fn poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    mode=="EDIT" && target(e,t).is_ok_and(|(ob,data)|e.value(ob).is_ok_and(|v|matches!(v.int("type"),2|3) && v.ptr("id.lib")==0)
        &&e.value(data).is_ok_and(|v|v.ptr("id.lib")==0))
}
fn curve_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    poll(e,t,mode) && target(e,t).is_ok_and(|(ob,_)|e.value(ob).is_ok_and(|v|v.int("type")==2))
}
fn surface_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    poll(e,t,mode) && target(e,t).is_ok_and(|(ob,_)|e.value(ob).is_ok_and(|v|v.int("type")==3))
}
fn texture_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    target(e,t).is_ok_and(|(ob,cu)|e.value(ob).is_ok_and(|v|v.ptr("id.lib")==0&&matches!(v.int("type"),2..=4))
        &&e.value(cu).is_ok_and(|v|v.ptr("id.lib")==0))
}
fn selected(s:&Spline)->bool {s.points.iter().any(|p|p.selected())}

fn spline_direction(s:&Spline,i:usize,world:glam::DMat4)->Vec3 {
    let p=s.points[i];
    let last=s.size[0].min(s.points.len())-1;
    let coord=|j|s.points.get(j).map(|p:&Point|p.co);
    let (prev,next)=if s.kind==1 {(Some(p.handles[0]),Some(p.handles[1]))}
        else if i>last {(None,None)}
        else {
            let cyclic=s.flags[0]&1!=0;
            (i.checked_sub(1).and_then(coord).or_else(||cyclic.then(||s.points[last].co)),
             (i<last).then(||s.points[i+1].co).or_else(||cyclic.then(||s.points[0].co)))
        };
    let slope=prev.map_or(Vec3::ZERO,|q|(q-p.co).normalize_or_zero())
        +next.map_or(Vec3::ZERO,|q|(p.co-q).normalize_or_zero());
    world.transform_vector3(slope.as_dvec3()).as_vec3().normalize_or_zero()
}

fn advanced_selection(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (ob,cu)=target(e,t)?;
    let mut splines=e.collection_items(cu,"splines")?.into_iter().map(|h| Ok((h,e.legacy_edit_spline(h)?))).collect::<Rna<Vec<_>>>()?;
    if op=="select_random" {
        let ratio=number(k,"ratio",0.5,0.,1.)?;
        let on=choice(k,"action","SELECT",&["SELECT","DESELECT"])?=="SELECT";
        let total=splines.iter().map(|(_,s)|s.points.iter().filter(|p|!p.hidden).count()).sum::<usize>();
        let mut picks=vec![false;total];
        picks[..(total as f32*ratio) as usize].fill(true);
        BlenderRandom::new(seed(k)?).shuffle(&mut picks);
        let mut pick=picks.into_iter();
        for (h,s) in &mut splines {
            let mut changed=false;
            for p in s.points.iter_mut().filter(|p|!p.hidden) {
                if pick.next()==Some(true) && p.selection!=[on;3] {p.select(on);changed=true;}
            }
            if changed {e.legacy_write_edit_spline(cu,Some(*h),s,false)?;}
        }
    } else if op=="select_similar" {
        let prop=choice(k,"type","WEIGHT",&["TYPE","RADIUS","WEIGHT","DIRECTION"])?;
        let compare=choice(k,"compare","EQUAL",&["EQUAL","GREATER","LESS"])?;
        let threshold=number(k,"threshold",0.1,0.,f32::MAX.into())?;
        if !splines.iter().any(|(_,s)|selected(s)) {return Err(ShimError::value("no control point selected"));}
        if prop=="DIRECTION" {
            let world=super::mesh_edit::object_world_dmat4(e,ob)?;
            let directions=splines.iter().map(|(_,s)|(0..s.points.len()).map(|i|spline_direction(s,i,world)).collect::<Vec<_>>()).collect::<Vec<_>>();
            let mut references=Vec::new();
            for ((_,s),dirs) in splines.iter().zip(&directions) {
                references.extend(s.points.iter().zip(dirs).filter(|(p,_)|!p.hidden&&p.selection[0]).map(|(_,d)|*d));
            }
            let cosine=(std::f32::consts::PI*threshold).cos();
            for ((h,s),dirs) in splines.iter_mut().zip(directions) {
                let mut changed=false;
                for (p,d) in s.points.iter_mut().zip(dirs).filter(|(p,_)|!p.hidden&&p.selection!=[true;3]) {
                    if let Some(q)=references.iter().min_by(|a,b|a.distance_squared(d).total_cmp(&b.distance_squared(d))) {
                        let delta=d.dot(*q).abs().clamp(0.,1.)-cosine;
                        let delta=if s.kind==1 {-delta}else{delta};
                        let similar=match compare {"GREATER"=>delta>=-threshold,"LESS"=>delta<=threshold,_=>delta.abs()<=threshold};
                        if similar {p.select(true);changed=true;}
                    }
                }
                if changed {e.legacy_write_edit_spline(cu,Some(*h),s,false)?;}
            }
            return Ok(FINISHED);
        }
        let get=|p:&Point|if prop=="RADIUS" {p.radius}else{p.softbody_weight};
        let mut kinds=0;
        let mut references=Vec::new();
        for (_,s) in &splines {
            if selected(s) {kinds|=s.kind;}
            if prop!="TYPE" {references.extend(s.points.iter().filter(|p|!p.hidden&&p.selection[0]).map(get));}
        }
        references.sort_unstable_by(f32::total_cmp);
        for (h,s) in &mut splines {
            let mut changed=false;
            for p in s.points.iter_mut().filter(|p|!p.hidden&&p.selection!=[true;3]) {
                let found=if prop=="TYPE" {s.kind&kinds!=0} else {
                    let value=get(p);
                    match compare {
                        "GREATER"=>references.first().is_some_and(|&r|value-r+threshold>=0.),
                        // Blender searches the nearest reference to FLT_MAX, whose squared distance
                        // overflows, so "less" matches nothing.
                        "LESS"=>false,
                        _=>references.get(references.partition_point(|&r|r<value-threshold)).is_some_and(|&r|r<=value+threshold),
                    }
                };
                if found {p.select(true);changed=true;}
            }
            if changed {e.legacy_write_edit_spline(cu,Some(*h),s,false)?;}
        }
    } else {
        let cu_value=e.value(cu)?;
        let index=|path|cu_value.field(path).and_then(|_|usize::try_from(cu_value.int(path)).ok());
        let active=index("actnu").zip(index("actvert"));
        let Some((i,p))=active.filter(|&(i,p)|splines.get(i).is_some_and(|(_,s)|s.points.get(p).is_some_and(|p|p.selected()))) else {
            return if op=="select_row" {Ok(CANCELLED)} else {
                Err(ShimError::value(if e.value(ob)?.int("type")==3 {"Surface(s) have no active point"}else{"Curve(s) have no active point"}))
            };
        };
        if op=="select_row" {
            let (by_row,repeated)=e.legacy_next_select_row(cu,i,p);
            for (index,(h,s)) in splines.iter_mut().enumerate() {
                for (j,point) in s.points.iter_mut().enumerate() {
                    if repeated {point.select(false);}
                    if index==i && !point.hidden && if by_row {j/s.size[0]==p/s.size[0]}else{j%s.size[0]==p%s.size[0]} {point.select(true);}
                }
                if repeated||index==i {e.legacy_write_edit_spline(cu,Some(*h),s,false)?;}
            }
        } else {
            let nth=count(k,"nth",1,1,i32::MAX as u32)? as i64;
            let skip=count(k,"skip",1,1,i32::MAX as u32)? as i64;
            let offset=k.get("offset").map_or(Ok(0),|x|x.as_i64().and_then(|i|i32::try_from(i).ok()).map(i64::from).ok_or_else(||ShimError::value(format!("'offset' = {x} must be a signed 32-bit integer"))))?;
            let (h,s)=&mut splines[i];
            let width=s.size[0];
            for (j,point) in s.points.iter_mut().enumerate() {
                let depth=p.abs_diff(j) as i64;
                let depth=if s.kind==1 {depth}else{((p%width).abs_diff(j%width)+(p/width).abs_diff(j/width)) as i64};
                if (depth+offset).rem_euclid(nth+skip)<skip {point.select(false);}
            }
            e.legacy_write_edit_spline(cu,Some(*h),s,false)?;
        }
    }
    Ok(FINISHED)
}
fn protect_keys(e:&NativeEngine,h:Handle)->Rna<()> {
    if e.value(h)?.ptr("key")!=0 {Err(ShimError::unsupported("editing spline topology with shape keys is not supported"))} else {Ok(())}
}
fn edit_points(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (object,data)=target(e,t)?;
    if matches!(op,"shade_flat"|"shade_smooth")&&e.value(object)?.int("type")==3 {
        return Ok(CANCELLED);
    }
    let splines=e.collection_items(data,"splines")?;
    let default_select=!splines.iter().any(|&h|e.legacy_edit_spline(h).is_ok_and(|s|selected(&s)));
    let action=if op=="select_all" {choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?} else {""};
    let unselected=boolean(k,"unselected",false)?;
    let reveal_select=boolean(k,"select",true)?;
    let radius=number(k,"radius",1.,0.,f32::MAX.into())?;
    let soft=number(k,"weight",1.,0.,1.)?;
    let handle_kind=if op=="handle_type_set" {choice(k,"type","AUTOMATIC",&["AUTOMATIC","VECTOR","ALIGNED","FREE_ALIGN","TOGGLE_FREE_ALIGN"])?} else {""};
    let dir=if op=="cyclic_toggle" {choice(k,"direction","CYCLIC_U",&["CYCLIC_U","CYCLIC_V"])?} else {""};
    let calc_length=boolean(k,"calc_length",false)?;
    let mut changed=false;
    for h in splines {
        let mut s=e.legacy_edit_spline(h)?;
        let n=s.points.len();
        if n==0 {continue}
        let any=selected(&s);
        let initial=s.points.clone();
        let mut recalc=false;
        if op=="cyclic_toggle" && any {
            // Only NURBS patches take the direction; curves always close along U.
            let d=usize::from(s.kind==4 && s.size[1]>1 && dir=="CYCLIC_V");
            if s.size[d]>1 {s.flags[d]^=1;recalc=true;changed=true;}
        }
        if (op=="shade_flat"||op=="shade_smooth") && any && s.smooth != (op=="shade_smooth") {
            s.smooth=op=="shade_smooth";
            e.set_bool(h,"use_smooth",s.smooth)?;
            continue;
        }
        let cyclic=s.flags[0]&1!=0;
        let grid=s.size[1]>1;
        let adjacent=if !grid && matches!(op,"select_next"|"select_previous"|"select_more"|"select_less") {
            curve_adjacency(&s,op)
        } else {Vec::new()};
        if matches!(op, "smooth_radius" | "smooth_tilt" | "smooth_weight") {
            smooth_scalar_row(&mut s.points[..s.size[0]],&initial[..s.size[0]],op,s.kind==1);
        }
        for (i,p) in s.points.iter_mut().enumerate() {
            let chosen=p.selected();
            let previous=if i>0 && (!grid || i%s.size[0]!=0) {Some(i-1)} else if !grid&&cyclic {Some(n-1)} else {None};
            let next=if i+1<n && (!grid || (i+1)%s.size[0]!=0) {Some(i+1)} else if !grid&&cyclic {Some(0)} else {None};
            match op {
                "select_all" if !p.hidden=>match action {
                    "SELECT"=>p.select(true),"DESELECT"=>p.select(false),"INVERT"=>p.selection=p.selection.map(|x|!x),_=>p.select(default_select),
                },
                "de_select_first" if i==0&&!p.hidden=>p.select(!chosen),
                "de_select_last" if i+1==n&&!p.hidden=>p.select(!chosen),
                "select_linked" if any&&!p.hidden=>p.select(true),
                "select_next" | "select_previous" | "select_more" | "select_less" if !grid=>{
                    if let Some(on)=adjacent[i] {p.select(on);}
                }
                "select_next" | "select_previous" | "select_more" | "select_less" if !p.hidden=>{
                    let above=(grid && i>=s.size[0]).then(||i-s.size[0]);
                    let below=(grid && i+s.size[0]<n).then_some(i+s.size[0]);
                    let neighbors=[previous,next,above,below];
                    let get=|j:usize|initial[j].selected();
                    let select=match op {
                        "select_next"=>chosen||previous.is_some_and(get),
                        "select_previous"=>chosen||next.is_some_and(get),
                        "select_more"=>chosen||neighbors.into_iter().flatten().any(get),
                        _=>chosen&&neighbors.into_iter().flatten().all(get),
                    };
                    if chosen!=select {p.select(select);}
                }
                "hide" if !p.hidden && chosen!=unselected=>{p.hidden=true;p.select(false);}
                "reveal" if p.hidden=>{p.hidden=false;p.select(reveal_select);}
                "radius_set" if chosen=>p.radius=radius,
                "spline_weight_set" if chosen=>p.softbody_weight=soft,
                "tilt_clear" if chosen=>p.tilt=0.,
                "handle_type_set" if s.kind==1 && chosen=>{
                    let code=match handle_kind {"AUTOMATIC"=>1,"VECTOR"=>2,"ALIGNED"=>3,"FREE_ALIGN"=>0,_=>if p.handle_types==[0,0] {3}else{0}};
                    for j in 0..2 {if p.selection[2*j] {p.handle_types[j]=code;}}
                    recalc=true;
                }
                // Automatic placement for the selected handle sides, at their old length unless asked.
                "normals_make_consistent" if s.kind==1 && n>1 && (p.selection[0]||p.selection[2])=>{
                    let auto=simple_handles(&initial,cyclic,i,[1;2]);
                    for side in 0..2 {
                        if !p.selection[2*side] {continue}
                        let out=auto[side]-p.co;
                        p.handles[side]=if calc_length || out==Vec3::ZERO {auto[side]}
                            else {p.co+out.normalize()*p.handles[side].distance(p.co)};
                    }
                    recalc=true;
                }
                "smooth" if i<s.size[0] && p.selection[1]=>{
                    let prev=if i>0 {Some(i-1)}else{cyclic.then_some(s.size[0]-1)};
                    let next=if i+1<s.size[0] {Some(i+1)}else{cyclic.then_some(0)};
                    if let (Some(a),Some(b))=(prev,next) {
                        p.translate((initial[a].co+initial[b].co-2.*p.co)/12.);
                        recalc|=s.kind==1;
                    }
                }
                _=>(),
            }
        }
        if op=="switch_direction" && any {
            if s.size[1]>1 {for row in s.points.chunks_exact_mut(s.size[0]) {row.reverse();}}
            else {s.points.reverse();}
            for p in &mut s.points {
                if s.kind==1 {p.handles.swap(0,1);p.handle_types.swap(0,1);p.selection.swap(0,2);}
                p.tilt=-p.tilt;
            }
        }
        if s.points!=initial || recalc {
            e.legacy_write_edit_spline(data,Some(h),&s,recalc)?;
            changed=true;
        }
    }
    Ok(if matches!(op,"switch_direction"|"reveal"|"cyclic_toggle")&&!changed {CANCELLED}else{FINISHED})
}

/// Blender's select next/previous/more/less on a curve: no wrap over a cyclic seam, a
/// selection just made is not extended again, and ends count as selected neighbours.
fn curve_adjacency(s:&Spline,op:&str)->Vec<Option<bool>> {
    let n=s.points.len();
    let bezier=s.kind==1;
    let mut on:Vec<bool>=s.points.iter().map(|p|p.selection[usize::from(bezier)]).collect();
    let hidden=|i:usize|s.points[i].hidden;
    let mut out=vec![None;n];
    if op=="select_less" {
        let mut skipped=false;
        for i in 0..n {
            if !on[i] || hidden(i) || (skipped && !bezier) {skipped=false;continue}
            let mut count=usize::from(skipped);
            count+=if i==0 {1}else{usize::from(on[i-1] && !hidden(i-1))};
            count+=if i+1==n {1}else{usize::from(on[i+1] && !hidden(i+1))};
            skipped=count!=2;
            if skipped {on[i]=false;out[i]=Some(false);}
        }
        return out;
    }
    let steps:&[bool]=match op {"select_next"=>&[true],"select_previous"=>&[false],_=>&[true,false]};
    for &forward in steps {
        let mut skipped=false;
        for step in 0..n.saturating_sub(1) {
            let i=if forward {step}else{n-1-step};
            let j=if forward {i+1}else{i-1};
            if skipped || !on[i] || hidden(i) {skipped=false;continue}
            if !on[j] && !hidden(j) {on[j]=true;out[j]=Some(true);skipped=true;}
        }
    }
    out
}

/// Where an automatic (1) or vector (2) handle of one Bézier point goes; other types stay.
fn simple_handles(points:&[Point],cyclic:bool,i:usize,types:[i64;2])->[Vec3;2] {
    let n=points.len();
    let center=points[i].co;
    let left=if i>0 {center-points[i-1].co} else if cyclic {center-points[n-1].co} else {points[1].co-center};
    let right=if i+1<n {points[i+1].co-center} else if cyclic {points[0].co-center} else {left};
    let length=|v:Vec3|{let l=v.length();if l==0. {1.}else{l}};
    let (a,b)=(length(left),length(right));
    let tangent=(left/a+right/b).normalize_or_zero()/2.5614;
    let [l,r]=points[i].handles;
    [
        match types[0] {1=>center-tangent*a.min(5.*b),2=>center-left/3.,_=>l},
        match types[1] {1=>center+tangent*b.min(5.*a),2=>center+right/3.,_=>r},
    ]
}

fn smooth_scalar_row(row: &mut [Point], initial: &[Point], op: &str, bezier: bool) {
    let read=|p:&Point|match op {"smooth_radius"=>p.radius,"smooth_tilt"=>p.tilt,_=>p.softbody_weight};
    let mut i=0;
    while i<row.len() {
        if !initial[i].selection[1] {i+=1;continue;}
        let start=i;
        while i<row.len() && initial[i].selection[1] {i+=1;}
        let end=i;
        let left=start.saturating_sub(1);
        let right=end.min(row.len()-1);
        let x=read(&initial[left]);
        let y=read(&initial[right]);
        for (position,p) in row.iter_mut().enumerate().take(end).skip(start) {
            let value=if left==right {x}
                else if end-start==1 && position==0 { y }
                else if end-start==1 && position+1==initial.len() { if bezier {(x+f32::MAX)*0.5}else{x} }
                else if end-start==1 && bezier {x}
                else { x+(y-x)*((position-left) as f32/(right-left) as f32) };
            match op {"smooth_radius"=>p.radius=value,"smooth_tilt"=>p.tilt=value,_=>p.softbody_weight=value}
        }
    }
}

fn surface_selection(s: &Spline) -> Rna<Vec<Spline>> {
    let [u,v]=s.size;
    let rows:Vec<_>=(0..v).map(|r|s.points[r*u..(r+1)*u].iter().all(|p|p.selected())).collect();
    let cols:Vec<_>=(0..u).map(|c|(0..v).all(|r|s.points[r*u+c].selected())).collect();
    let rectangular=s.points.iter().enumerate().all(|(i,p)|p.selected()==(rows[i/u]||cols[i%u]));
    if !rectangular || (rows.contains(&true)&&cols.contains(&true)) {
        return Err(ShimError::unsupported("surface splitting needs complete rows or complete columns"));
    }
    let by_row=rows.contains(&true);
    let selected=if by_row {&rows}else{&cols};
    let mut result=Vec::new();
    let mut start=0;
    for group in selected.chunk_by(|a,b|a==b) {
        if group[0] {
            let end=start+group.len();
            let (points,size)=if by_row {
                (s.points[start*u..end*u].to_vec(),[u,group.len()])
            } else if group.len()==1 {
                ((0..v).map(|r|s.points[r*u+start]).collect(),[v,1])
            } else {
                ((0..v).flat_map(|r|s.points[r*u+start..r*u+end].iter().copied()).collect(),[group.len(),v])
            };
            result.push(subset(s,points,Some(size)));
        }
        start+=group.len();
    }
    Ok(result)
}

fn subset(s:&Spline,points:Vec<Point>,size:Option<[usize;2]>)->Spline {
    let n=points.len();
    let flags=if n==s.points.len(){s.flags}else{[s.flags[0]&!1,s.flags[1]&!1]};
    let size=size.unwrap_or([n,usize::from(s.kind!=1)]);
    Spline {kind:s.kind,size,flags,order:[s.order[0].min(size[0] as i64),s.order[1].min(size[1] as i64)],resolution:s.resolution,material:s.material,smooth:s.smooth,points}
}
/// The runs `adduplicateflagNurb` copies, as point indices and whether the copy stays cyclic.
fn duplicate_runs(n:usize,cyclic:bool,on:impl Fn(usize)->bool)->Vec<(Vec<usize>,bool)> {
    let mut out=Vec::new();
    let (mut i,mut wrap)=(0,0);
    while i<n {
        if !on(i) {i+=1;continue}
        let start=i;
        while i+1<n && on(i+1) {i+=1;}
        if cyclic && start==0 && i+1!=n {wrap=i+1;}
        else {
            let mut run:Vec<_>=(start..=i).collect();
            if i+1==n {run.extend(0..std::mem::take(&mut wrap));}
            let closed=cyclic && run.len()==n;
            out.push((run,closed));
        }
        i+=1;
    }
    if wrap!=0 {out.push(((0..wrap).collect(),false));}
    out
}

/// The pieces `curve_delete_segments` leaves behind, in Blender's order.
fn segment_runs(n:usize,mut cyclic:bool,split:bool,on:impl Fn(usize)->bool)->Vec<(Vec<usize>,bool)> {
    let mut out=Vec::new();
    let mut start=None;
    let (mut end,mut wrap,mut cut)=(0,0,false);
    for i in 0..n {
        if !on(i) {
            end=i;
            start.get_or_insert(i);
            if i+1<n {continue}
        } else if i+1<n && !on(i+1) {continue}
        let Some(first)=start.take() else {continue};
        cut=true;
        let piece:Vec<usize>;
        let whole;
        if first<=1 && i+1==n {
            if first==1 && end!=i {cyclic=false;}
            piece=(0..n).collect();
            whole=true;
        } else if first==0 {
            end+=1;
            whole=false;
            if cyclic && on(n-1) && on(n-2) {piece=std::iter::once(n-1).chain(0..=end).collect();}
            else if cyclic {wrap=end+1;continue;}
            else {piece=(0..=end).collect();}
        } else if end+1==n {
            let mut run:Vec<_>=(first-1..=end).collect();
            if cyclic && on(0) && on(1) {run.push(0);}
            else {run.extend(0..std::mem::take(&mut wrap));}
            piece=run;
            whole=false;
        } else {
            piece=(first-1..=end+1).collect();
            whole=false;
        }
        out.push((piece,cyclic && whole));
    }
    if !split && cut && n>2 && !cyclic {
        if on(0) && on(1) {out.push((vec![0],false));}
        if on(n-1) && on(n-2) {out.push((vec![n-1],false));}
    }
    out
}

/// The spline made of whole columns (`along_u`) or rows of `s`.
fn pick(s:&Spline,along_u:bool,run:&[usize],cyclic:bool)->Spline {
    let [u,v]=s.size;
    let (points,size):(Vec<Point>,[usize;2])=if v<=1 {
        (run.iter().map(|&i|s.points[i]).collect(),[run.len(),v])
    } else if along_u {
        ((0..v).flat_map(|row|run.iter().map(move |&c|s.points[row*u+c])).collect(),[run.len(),v])
    } else {
        (run.iter().flat_map(|&row|s.points[row*u..(row+1)*u].iter().copied()).collect(),[u,run.len()])
    };
    let axis=usize::from(!along_u);
    let mut flags=s.flags;
    flags[axis]=(flags[axis]&!1)|i64::from(cyclic);
    let mut order=s.order;
    if s.kind!=1 {order[axis]=order[axis].min((size[axis] as i64).max(2));}
    Spline {size,flags,order,points,..*s}
}

/// Which way a selection splits: along U when every column is all or nothing, else V.
fn split_axis(s:&Spline)->Option<bool> {
    let [u,v]=s.size;
    if v<=1 {return Some(true);}
    let on=|row:usize,col:usize|s.points[row*u+col].selected();
    if (0..u).all(|c|(1..v).all(|r|on(r,c)==on(0,c))) {return Some(true);}
    (0..v).all(|r|(1..u).all(|c|on(r,c)==on(r,0))).then_some(false)
}

/// The spline's remains once its selected segments are gone; unsplittable patches stay whole.
fn segments_left(s:&Spline,split:bool)->Vec<Spline> {
    let Some(along_u)=split_axis(s) else {return vec![s.clone()];};
    let [u,v]=s.size;
    let (n,stride)=if along_u {(u,1)}else{(v,u)};
    let cyclic=s.flags[usize::from(!along_u)]&1!=0;
    segment_runs(n,cyclic,split,|i|s.points[i*stride].selected()).into_iter()
        .map(|(run,closed)|pick(s,along_u,&run,closed)).collect()
}

/// Write `pieces` in place of `spline`, returning the records that now hold them.
fn replace_spline(e:&mut NativeEngine,curve:Handle,spline:Handle,pieces:&[Spline],recalc:bool)->Rna<Vec<Handle>> {
    if pieces.is_empty() {
        e.legacy_spline_remove(curve,spline)?;
        return Ok(Vec::new());
    }
    let mut records=vec![spline];
    for _ in 1..pieces.len() {records.push(e.legacy_spline_fork(curve,spline)?);}
    for (&record,piece) in records.iter().zip(pieces) {
        e.legacy_write_edit_spline(curve,Some(record),piece,recalc)?;
    }
    Ok(records)
}

fn split_delete(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (ob,data)=target(e,t)?;
    protect_keys(e,data)?;
    let del=if op=="delete" {choice(k,"type","VERT",&["VERT","SEGMENT"])?} else {"VERT"};
    let from_macro=op=="duplicate_move";
    let split=op=="split"||op=="separate";
    let copying=split||from_macro||op=="duplicate";
    let delta=if from_macro {
        reject_extra(&nested(k,"CURVE_OT_duplicate")?,&[])?;
        let m=super::mesh_edit::object_world_dmat4(e,ob)?;
        if m.determinant()==0. {return Err(ShimError::value("curve transform is singular"))}
        m.inverse().transform_vector3(translation(k)?.as_dvec3()).as_vec3()
    }else{Vec3::ZERO};
    let surface=e.value(ob)?.int("type")==3;
    let mut splines=e.collection_items(data,"splines")?.into_iter()
        .map(|h|e.legacy_edit_spline(h).map(|s|(h,s))).collect::<Rna<Vec<_>>>()?;
    if !splines.iter().any(|(_,s)|selected(s)) {return Ok(if op=="dissolve_verts" {FINISHED}else{CANCELLED});}

    // Copies are taken from the splines as they were.
    let mut copies=Vec::new();
    if copying {
        for (index,(_,s)) in splines.iter().enumerate() {
            if !selected(s) {continue}
            let pieces=if s.size[1]>1 {
                if s.points.iter().all(|p|p.selected()) {vec![s.clone()]} else {surface_selection(s)?}
            } else {
                duplicate_runs(s.points.len(),s.flags[0]&1!=0,|i|s.points[i].selected()).into_iter()
                    .map(|(run,closed)|pick(s,true,&run,closed)).collect()
            };
            for mut piece in pieces {
                for p in &mut piece.points {if !p.hidden {p.select(true);}}
                if delta!=Vec3::ZERO {for p in &mut piece.points {p.translate(delta);}}
                // Blender refreshes the end handles of the copies a split makes.
                if split && piece.kind==1 && piece.points.len()>1 {
                    let cyclic=piece.flags[0]&1!=0;
                    for i in [0,piece.points.len()-1] {
                        piece.points[i].handles=simple_handles(&piece.points,cyclic,i,piece.points[i].handle_types);
                    }
                }
                copies.push((index,piece));
            }
        }
        if copies.is_empty() {return Ok(CANCELLED);}
    }

    if op=="separate" {
        let copy=e.object_copy_linked(ob)?;
        let new_data=e.copy_id(data)?;
        let records=e.collection_items(new_data,"splines")?;
        let mut order=Vec::with_capacity(copies.len());
        for (index,record) in records.into_iter().enumerate() {
            let pieces:Vec<_>=copies.iter().filter(|(i,_)|*i==index).map(|(_,s)|s.clone()).collect();
            order.extend(replace_spline(e,new_data,record,&pieces,false)?);
        }
        e.legacy_splines_reorder(new_data,&order)?;
        e.set_ptr(copy,"data",Some(new_data))?;
        e.set_i32(copy,"mode",0)?;
        if e.object_selected(ob)? {e.set_object_selected(copy,true)?;}
    }

    // Fork the copies first: a split may remove the spline they come from.
    let mut appended=Vec::new();
    if copying && op!="separate" {
        for (index,piece) in &copies {
            let record=e.legacy_spline_fork(data,splines[*index].0)?;
            e.legacy_write_edit_spline(data,Some(record),piece,from_macro)?;
            appended.push(record);
        }
    }
    if split || (del=="SEGMENT" && !surface) {
        let mut order=Vec::new();
        for (record,s) in &splines {
            let mut pieces=segments_left(s,split);
            if split {for p in pieces.iter_mut().flat_map(|s|&mut s.points) {p.selection=[false;3];}}
            order.extend(replace_spline(e,data,*record,&pieces,true)?);
        }
        order.extend(appended);
        e.legacy_splines_reorder(data,&order)?;
    } else if copying {
        for (record,s) in &mut splines {
            if !selected(s) {continue}
            for p in &mut s.points {if !p.hidden {p.select(false);}}
            e.legacy_write_edit_spline(data,Some(*record),s,false)?;
        }
    } else {
        for (record,s) in &mut splines {
            let n=s.points.iter().filter(|p|p.selected()).count();
            if n==0 {continue}
            if n==s.points.len() || (surface && del=="VERT" && n+1==s.points.len()
                && s.points.last().is_some_and(|p| !p.selected()))
            {
                e.legacy_spline_remove(data,*record)?;
                continue;
            }
            if op=="dissolve_verts" && s.points.len()>2 {
                // Every selected run with a point on both sides, around the seam too.
                let count=s.points.len();
                let chosen:Vec<bool>=s.points.iter().map(|p|p.selected()).collect();
                for first in 0..count {
                    if !chosen[first] || chosen[(first+count-1)%count] {continue}
                    let len=(1..count).find(|&k|!chosen[(first+k)%count]).unwrap_or(count);
                    e.legacy_curve_fit_removed_span(data,s,first,len)?;
                }
            }
            let result=if s.size[1]>1 {
                let [u,v]=s.size;
                let rows=(0..v).filter(|&r| s.points[r*u..(r+1)*u].iter().all(|p|p.selected())).collect::<Vec<_>>();
                let cols=(0..u).filter(|&c| (0..v).all(|r|s.points[r*u+c].selected())).collect::<Vec<_>>();
                let (points,size)=if rows.len()*u==n {
                    (s.points.chunks_exact(u).enumerate().filter(|(r,_)|!rows.contains(r)).flat_map(|(_,row)|row.iter().copied()).collect(),[u,v-rows.len()])
                } else if cols.len()*v==n {
                    (s.points.iter().copied().enumerate().filter_map(|(i,p)|(!cols.contains(&(i%u))).then_some(p)).collect(),[u-cols.len(),v])
                } else {continue};
                let transpose=size[0]==1 && size[1]>1 && cols.len()*v==n;
                let size=if transpose {[size[1],1]} else {size};
                let mut result=subset(s,points,Some(size));
                result.flags=s.flags;
                if transpose {result.order=[s.order[1].min(size[0] as i64),s.order[0]];}
                result
            } else {
                let run:Vec<_>=(0..s.points.len()).filter(|&i|!s.points[i].selected()).collect();
                pick(s,true,&run,s.flags[0]&1!=0)
            };
            e.legacy_write_edit_spline(data,Some(*record),&result,true)?;
        }
    }
    if op=="delete" {
        let spline=if del=="SEGMENT" {-1}else{e.value(data)?.int("actnu")};
        e.legacy_curve_set_active_point(data,spline,-1)?;
    }
    Ok(FINISHED)
}

fn spin(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    let (ob,cu)=target(e,t)?;
    protect_keys(e,cu)?;
    let vec=|name|->Rna<Vec3>{
        Ok(super::vector3(k,name)?.map(|v|serde_json::from_value::<[f32;3]>(v)
            .map(Vec3::from).map_err(|err|ShimError::value(err.to_string()))).transpose()?.unwrap_or(Vec3::ZERO))
    };
    let world=super::mesh_edit::object_world_dmat4(e,ob)?;
    if world.determinant()==0. {return Err(ShimError::value("surface object transform is singular"));}
    let inverse=world.inverse();
    let view=super::viewport::Viewport::from_context(e,t).ok();
    let (center,axis)=if t.invoked(){
        let scene=e.value(t.scene(e)?)?;
        (Vec3::from_array(scene.floats("cursor.location")),view.map_or(Vec3::Z,|v|v.inverse_view.z_axis.truncate()))
    }else{(vec("center")?,vec("axis")?)};
    let center=inverse.transform_point3(center.as_dvec3());
    let axis=axis.normalize_or_zero();
    let rotate=if axis==Vec3::ZERO {glam::DMat4::IDENTITY}
        else{glam::DMat4::from_axis_angle(axis.as_dvec3(),std::f64::consts::FRAC_PI_4)};
    let rotate=inverse*rotate*world;
    let q=std::f64::consts::SQRT_2;
    let view=view.map_or(glam::DMat4::IDENTITY,|v|v.view.as_dmat4());
    let frame=view*world;
    let scale=[q,q.recip()].map(|s|frame.inverse()*glam::DMat4::from_scale(glam::DVec3::new(s,s,1.))*frame);
    let mut splines=e.collection_items(cu,"splines")?.into_iter()
        .map(|h|e.legacy_edit_spline(h).map(|s|(h,s,false))).collect::<Rna<Vec<_>>>()?;
    if !splines.iter().any(|(_,s,_)|selected(s)){return Ok(CANCELLED);}
    let mut completed=0;
    for i in 0..7 {
        let mut extruded=false;
        for (_,s,changed) in &mut splines {
            if let Some(next)=surface_extrude(s) {
                *changed|=s.size!=next.size||s.points!=next.points;
                *s=next;
                extruded=true;
            }
        }
        if !extruded{break;}
        completed+=1;
        for (_,s,changed) in &mut splines {
            for p in s.points.iter_mut().filter(|p|p.selection[0]) {
                p.co=(center+scale[i%2].transform_vector3(rotate.transform_vector3(p.co.as_dvec3()-center))).as_vec3();
                p.nurbs_weight*=if i%2==0{std::f32::consts::FRAC_1_SQRT_2}else{std::f32::consts::SQRT_2};
                *changed=true;
            }
        }
    }
    for (h,mut s,mut changed) in splines {
        if completed==7 && selected(&s) {
            s.order[1]=3;
            s.flags[1]|=7;
            changed=true;
        }
        if changed {e.legacy_write_edit_spline(cu,Some(h),&s,true)?;}
    }
    Ok(if completed>0 {FINISHED}else{CANCELLED})
}

const EXTRUDE_MODES:&[&str]=&["INIT","DUMMY","TRANSLATION","ROTATION","RESIZE","SKIN_RESIZE",
    "TOSPHERE","SHEAR","BEND","SHRINKFATTEN","TILT","TRACKBALL","PUSHPULL","CREASE",
    "VERTEX_CREASE","MIRROR","BONE_SIZE","BONE_ENVELOPE","BONE_ENVELOPE_DIST","CURVE_SHRINKFATTEN",
    "MASK_SHRINKFATTEN","BONE_ROLL","TIME_TRANSLATE","TIME_SLIDE","TIME_SCALE","TIME_EXTEND",
    "BWEIGHT","ALIGN","EDGESLIDE","SEQSLIDE","GPENCIL_OPACITY"];

fn surface_extrude_axis(legs:usize,leg_size:usize,mut selected:impl FnMut(usize,usize)->bool)
    ->Option<(usize,Vec<(usize,bool)>)> {
    let mut full=0;
    let mut partial=None;
    let mut last=None;
    let mut ends=Vec::new();
    let mut first_selected=false;
    let mut last_selected=false;
    for j in 0..legs {
        let count=(0..leg_size).filter(|&i|selected(j,i)).count();
        if count==leg_size {
            full+=1;
            first_selected|=j==0;
            last_selected|=j>0&&j+1==legs;
        } else if let Some(previous)=partial {
            if count!=previous {return None;}
        } else {partial=Some(count);}
        if last!=Some(count) {
            ends.push(if count==leg_size || j==0 {j}else{j-1});
            last=Some(count);
        }
    }
    ends.push(legs-1);
    if full>0 && (full<legs || legs==1) {
        if first_selected && (ends[0]<ends[1] || legs==1) {
            ends.insert(0,0);
            first_selected=false;
        }
        let n=ends.len();
        if last_selected && ends[n-2]<ends[n-1] {ends.push(legs-1);}
    }
    let first_selected=first_selected && ends.len()>2;
    let mut rows=Vec::with_capacity(legs+ends.len()-2);
    for (i,limits) in ends.windows(2).enumerate(){
        let selected=first_selected ^ (i%2==1);
        rows.extend((limits[0]..=limits[1]).map(|j|(j,selected)));
    }
    Some((full,rows))
}

fn surface_extrude(s:&Spline)->Option<Spline> {
    let [width,height]=s.size;
    if s.kind!=4 || width==0 || height==0 {return None;}
    let (full,u)=surface_extrude_axis(width,height,|u,v|s.points[v*width+u].selection[0])?;
    let v=if width==1 || (height==1 && full!=width) {vec![(0,false)]}
        else{surface_extrude_axis(height,width,|v,u|s.points[v*width+u].selection[0])?.1};
    let mut points=Vec::with_capacity(u.len()*v.len());
    for (y,sy) in v.iter().copied() {
        for (x,sx) in u.iter().copied() {
            let mut p=s.points[y*width+x];
            if !p.hidden {p.select(sx||sy);}
            points.push(p);
        }
    }
    let mut result=subset(s,points,Some([u.len(),v.len()]));
    result.flags=s.flags;
    if height==1 && v.len()>1 {result.order[1]=2;}
    Some(result)
}

fn extrude_curve(s:&Spline,active:Option<usize>,handles_visible:bool)->Option<(Spline,Option<usize>)> {
    let points=&s.points;
    let count=points.len();
    if count==0{return None;}
    let bezier=s.kind==1;
    let selected=|i:usize|if bezier && !handles_visible {points[i].selection[1]}else{points[i].selected()};
    let cyclic=bezier && count>1 && s.flags[0]&1!=0;
    let add_first=count==1 || !cyclic && selected(0)&&selected(1);
    let add_last=count>1 && !cyclic && selected(count-2)&&selected(count-1);
    let mut prev=if cyclic{Some(count-1)}else{None};
    let mut prev_selected=prev.is_some_and(selected);
    let transitions=(0..count).filter(|&i| {
        if i==0 {if cyclic{selected(count-1)!=selected(0)}else{add_first&&selected(0)}}
        else{selected(i-1)!=selected(i)}
    }).count();
    if transitions==0 && !add_last{return None;}
    let mut out=Vec::with_capacity(count+transitions+usize::from(add_last));
    let mut new_active=None;
    for (i,&p) in points.iter().enumerate() {
        let current=selected(i);
        if (prev.is_some() || add_first) && current!=prev_selected {
            let mut duplicate=if current{p}else{points[prev.unwrap()]};
            duplicate.select(false);
            out.push(duplicate);
        }
        if active==Some(i){new_active=Some(out.len());}
        let mut p=p;
        if bezier&&current {p.selection[1]=true;}
        out.push(p);
        prev=Some(i);
        prev_selected=current;
    }
    if add_last {
        let mut p=points[count-1];
        p.select(false);
        out.push(p);
    }
    let mut result=subset(s,out,Some([count+transitions+usize::from(add_last),s.size[1]]));
    result.flags=s.flags;
    result.order=s.order;
    Some((result,new_active))
}

fn extrude(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (active,_)=target(e,t)?;
    let inside=if op=="extrude_move"{nested(k,"CURVE_OT_extrude")?}else{Map::new()};
    reject_extra(&inside,&["mode"])?;
    choice(if op=="extrude_move"{&inside}else{k},"mode","TRANSLATION",EXTRUDE_MODES)?;
    let vertex_add=op=="vertex_add";
    let world_delta=if op=="extrude_move"{translation(k)?.as_dvec3()}else{glam::DVec3::ZERO};
    let location=if vertex_add {
        let p=super::vector3(k,"location")?.unwrap_or_else(||json!([0.,0.,0.]));
        Some(glam::DVec3::from_array(serde_json::from_value::<[f64;3]>(p).map_err(ShimError::value)?))
    }else{None};
    let mut owners=std::collections::HashSet::new();
    let objects=std::iter::once(active).chain(if vertex_add{Vec::new()}else{t.selected(e)?});
    let handles_visible=t.area_space(e).and_then(|(kind,h)|(kind==1).then_some(h)).and_then(|h|e.value(h).ok())
        .is_none_or(|v|v.int("overlay.handle_display")!=2);
    e.transaction(|e|{
        for ob in objects {
            let record=e.value(ob)?;
            let ty=record.int("type");
            if !matches!(ty,2|3)||record.int("mode")!=1||record.ptr("id.lib")!=0 {continue;}
            let Some(data)=e.ptr(ob,"data")? else{continue;};
            if !owners.insert(data) || e.value(data)?.ptr("id.lib")!=0 {continue;}
            protect_keys(e,data)?;
            let inverse=if location.is_some() || world_delta!=glam::DVec3::ZERO {
                let inverse=super::mesh_edit::object_world_dmat4(e,ob)?.inverse();
                if !inverse.is_finite(){return Err(ShimError::value("curve transform is singular"));}
                inverse
            }else{glam::DMat4::IDENTITY};
            let raw=e.value(data)?;
            let active_spline=usize::try_from(raw.int("actnu")).ok();
            let active_point=usize::try_from(raw.int("actvert")).ok();
            let is_2d=raw.int("flag")&1==0;
            let resolution=raw.int("resolu");
            let handles=e.collection_items(data,"splines")?;
            let mut edits=Vec::new();
            let mut center=Vec3::ZERO;
            let mut count=0;
            let mut changed=false;
            let mut next_active=None;
            for (i,&h) in handles.iter().enumerate() {
                let s=e.legacy_edit_spline(h)?;
                let selected=|p:&Point|if s.kind==1 && !handles_visible {p.selection[1]}else{p.selected()};
                if vertex_add {
                    for p in s.points.iter().filter(|p|selected(p)) {center+=p.co;count+=1;}
                }else if !s.points.iter().any(selected){continue;}
                let point=(active_spline==Some(i)).then_some(active_point).flatten();
                let output=if ty==3 {surface_extrude(&s).map(|o|(o,None))}
                    else {extrude_curve(&s,point,handles_visible)};
                if let Some((output,point))=output {
                    changed=true;
                    next_active=next_active.or(point);
                    edits.push((h,output));
                }else if vertex_add{edits.push((h,s));}
            }
            let mut delta=inverse.transform_vector3(world_delta).as_vec3();
            if let Some(location)=location {
                let mut location=inverse.transform_point3(location).as_vec3();
                if changed && count!=0 {
                    delta=location-center/count as f32;
                    if is_2d{delta.z=0.;}
                }else{
                    if is_2d{location.z=0.;}
                    let template=active_spline.and_then(|i|handles.get(i)).map(|&h|e.legacy_edit_spline(h)).transpose()?;
                    let mut point=template.as_ref().map_or(Point {
                        co:location,handles:[location;2],handle_types:[1;2],selection:[true;3],hidden:false,
                        nurbs_weight:1.,radius:1.,tilt:0.,softbody_weight:1.,
                    },|s|s.points[0]);
                    point.co=location;
                    point.handles=[location-Vec3::X,location+Vec3::X];
                    point.handle_types=[1;2];
                    point.select(true);
                    let spline=if let Some(s)=template {
                        Spline{size:[1,1],points:vec![point],..s}
                    }else{
                        Spline{kind:1,size:[1,0],flags:[0,0],order:[4,0],resolution:[resolution,0],
                            material:0,smooth:true,points:vec![point]}
                    };
                    e.legacy_write_edit_spline(data,None,&spline,false)?;
                    continue;
                }
            }
            for (h,mut s) in edits {
                let bezier=s.kind==1;
                let sel=|p:&Point|if bezier&&!handles_visible{p.selection[1]}else{p.selected()};
                if delta!=Vec3::ZERO {
                    for p in &mut s.points {if sel(p){p.translate(delta);}}
                }
                if vertex_add && bezier && s.flags[0]&1==0 && s.points.len()>1 {
                    let last=s.points.len()-1;
                    for (i,j) in [(0,1),(last,last-1)] {
                        if !sel(&s.points[i]){continue;}
                        let center=s.points[i].co;
                        let d=(s.points[j].co-center)/2.5614*if i==0{1.}else{-1.};
                        s.points[i].handles=[center-d,center+d];
                    }
                }
                e.legacy_write_edit_spline(data,Some(h),&s,bezier&&(op!="extrude"||delta!=Vec3::ZERO))?;
            }
            if let Some(point)=next_active {e.legacy_curve_set_active_point(data,active_spline.unwrap() as i64,point as i64)?;}
        }
        Ok(FINISHED)
    })
}

fn subdivision_axis(full:&[bool],cuts:usize)->Vec<(usize,usize,f32)>{
    let extra=full.windows(2).filter(|pair|pair[0]&&pair[1]).count()*cuts;
    let mut map=Vec::with_capacity(full.len()+extra);
    for i in 0..full.len() {
        map.push((i,i,0.));
        if full[i]&&full.get(i+1)==Some(&true) {
            map.extend((1..=cuts).map(|cut|(i,i+1,cut as f32/(cuts+1) as f32)));
        }
    }
    map
}

fn subdivide(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str> {
    let (_,data)=target(e,t)?;
    protect_keys(e,data)?;
    let cuts=count(k,"number_cuts",1,1,1000)?;
    for h in e.collection_items(data,"splines")? {
        let s=e.legacy_edit_spline(h)?;
        if !selected(&s)||s.points.len()<2 {continue}
        let sizes=s.size;
        let bezier=s.kind==1;
        let interpolate=|a:Point,b:Point,u:f32,template:Point| Point {
            co:a.co.lerp(b.co,u),
            nurbs_weight:a.nurbs_weight*(1.-u)+b.nurbs_weight*u,
            radius:a.radius*u+b.radius*(1.-u),tilt:a.tilt*u+b.tilt*(1.-u),
            softbody_weight:a.softbody_weight*u+b.softbody_weight*(1.-u),
            ..template
        };
        if sizes[1]>1 {
            if s.kind!=4 {continue;}
            let [u,v]=sizes;
            let mut rows=s.points.chunks_exact(u).map(|row|row.iter().all(|p|p.selection[0])).collect::<Vec<_>>();
            let mut columns=(0..u).map(|i|s.points[i..].iter().step_by(u).all(|p|p.selection[0])).collect::<Vec<_>>();
            let full=rows.iter().all(|&x|x);
            if !full {
                if rows.windows(2).any(|w|w[0]&&w[1]) {columns.fill(false);}
                else {rows.fill(false);}
            }
            let x=subdivision_axis(&columns,cuts);
            let y=subdivision_axis(&rows,cuts);
            if [x.len(),y.len()]==sizes {continue;}
            if x.len()>i16::MAX as usize || y.len()>i16::MAX as usize {
                return Err(ShimError::range("invalid spline dimensions"));
            }
            let row_point=|row:usize,a:usize,b:usize,t:f32|{
                let p=s.points[row*u+a];
                if a==b {return p;}
                let q=s.points[row*u+b];
                interpolate(p,q,t,if full{q}else{p})
            };
            let mut points=Vec::with_capacity(x.len()*y.len());
            for &(a,b,t) in &y {
                for &(c,d,f) in &x {
                    let p=row_point(a,c,d,f);
                    points.push(if a==b{p}else{
                        let q=row_point(b,c,d,f);
                        interpolate(p,q,t,if full{q}else{p})
                    });
                }
            }
            let mut result=subset(&s,points,Some([x.len(),y.len()]));result.flags=s.flags;
            e.legacy_write_edit_spline(data,Some(h),&result,true)?;
        } else {
            let n=s.points.len();let cyclic=s.flags[0]&1!=0;
            let mut points=vec![s.points[0]];
            let steps=if cyclic{n}else{n-1};
            for i in 0..steps {
                let (a,mut b)=(s.points[i],s.points[(i+1)%n]);
                if a.selected()&&b.selected() {
                    let (mut p0,mut p1,mut p2,p3)=(a.co,a.handles[1],b.handles[0],b.co);
                    let mut previous=a;
                    for cut in 0..cuts {
                        let u=1./(cuts+1-cut) as f32;
                        let x=if bezier {
                            let mut x=interpolate(b,previous,u,b);
                            let (ab,bc,cd)=(p0.lerp(p1,u),p1.lerp(p2,u),p2.lerp(p3,u));
                            let (r,s)=(ab.lerp(bc,u),bc.lerp(cd,u));
                            x.co=r.lerp(s,u);x.handles=[r,s];
                            points.last_mut().unwrap().handles[1]=ab;
                            (p0,p1,p2)=(x.co,s,cd);
                            previous=x;
                            x
                        } else {interpolate(a,b,(cut+1) as f32/(cuts+1) as f32,b)};
                        points.push(x);
                    }
                    if bezier {b.handles[0]=p2;}
                }
                if i+1<n {points.push(b);}else if bezier{points[0].handles[0]=b.handles[0];}
            }
            if points.len()!=n {
                let mut result=subset(&s,points,None);result.flags=s.flags;
                e.legacy_write_edit_spline(data,Some(h),&result,bezier)?;
            }
        }
    }
    Ok(FINISHED)
}

fn segment(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    let (_,data)=target(e,t)?;
    protect_keys(e,data)?;
    let mut endpoints=Vec::new();
    for h in e.collection_items(data,"splines")? {
        let s=e.legacy_edit_spline(h)?;
        if s.size[1]>1||s.flags[0]&1!=0||s.points.is_empty(){continue}
        let head=s.points.first().is_some_and(|p|p.selected());let tail=s.points.len()>1&&s.points.last().is_some_and(|p|p.selected());
        if head||tail {endpoints.push((h,s,head,tail));}
    }
    if endpoints.len()==1 && endpoints[0].2 && endpoints[0].3 {
        e.set_bool(endpoints[0].0,"use_cyclic_u",true)?;
        return Ok(FINISHED);
    }
    if endpoints.len()!=2 || endpoints.iter().any(|(_,_,head,tail)|*head&&*tail) {return Err(ShimError::value("Cannot make segment"))}
    let (id1,mut a,head,_)=endpoints.remove(0);
    let (id2,mut b,_,tail)=endpoints.remove(0);
    if a.kind!=b.kind {return Err(ShimError::value("Cannot make segment between different spline types"))}
    for (s,reverse) in [(&mut a,head),(&mut b,tail)] {
        if reverse {
            s.points.reverse();
            for p in &mut s.points {if s.kind==1{p.handles.swap(0,1);p.handle_types.swap(0,1);p.selection.swap(0,2);}p.tilt=-p.tilt;}
        }
    }
    a.points.append(&mut b.points);a.size[0]=a.points.len();
    e.legacy_write_edit_spline(data,Some(id1),&a,true)?;
    e.legacy_spline_remove(data,id2)?;
    Ok(FINISHED)
}

fn spline_type(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    let (_,data)=target(e,t)?;
    protect_keys(e,data)?;
    let use_handles=boolean(k,"use_handles",false)?;
    // Blender's eNurbType: poly 0, Bézier 1, NURBS 4.
    let ty=match choice(k,"type","POLY",&["POLY","BEZIER","NURBS"])? {"POLY"=>0,"BEZIER"=>1,_=>4};
    let mut changed=false;
    let mut short=false;
    for h in e.collection_items(data,"splines")? {
        let mut s=e.legacy_edit_spline(h)?;
        if !selected(&s) {continue}
        changed=true;
        if s.kind==ty {continue}
        match (s.kind,ty) {
            (0,1)=>{
                for p in &mut s.points {
                    p.selection=[p.selection[0];3];
                    p.handles=[p.co;2];
                    p.handle_types=[2;2];
                    p.tilt=0.;
                }
                s.size=[s.points.len(),0];
            }
            (0,_)=>{
                s.order[0]=4;
                s.flags[0]&=1;
                for p in &mut s.points {p.nurbs_weight=1.;}
            }
            (1,_)=>{
                let mut points=Vec::with_capacity(s.points.len()*if use_handles {3}else{1});
                for p in &s.points {
                    let vertex=|co:Vec3,on:bool|Point{co,handles:[co;2],selection:[on;3],nurbs_weight:1.,tilt:0.,..*p};
                    if !use_handles || (ty==0 && p.handle_types==[2;2]) {
                        points.push(vertex(p.co,p.selection[1]));
                    } else {
                        points.extend([vertex(p.handles[0],p.selection[0]),vertex(p.co,p.selection[1]),vertex(p.handles[1],p.selection[2])]);
                    }
                }
                s.size=[points.len(),1];
                s.points=points;
                s.order=[4,1];
                if ty==4 {s.flags[0]=(s.flags[0]&1)|4;}
            }
            (_,1)=>{
                if s.points.len()<6 {short=true;continue}
                s.points=s.points.as_chunks::<3>().0.iter().map(|[a,b,c]|Point{
                    co:b.co,handles:[a.co,c.co],handle_types:[0;2],selection:[a.selection[0],b.selection[0],c.selection[0]],
                    tilt:0.,..*c
                }).collect();
                s.size=[s.points.len(),0];
            }
            _=>(),
        }
        s.kind=ty;
        e.legacy_write_edit_spline(data,Some(h),&s,true)?;
    }
    if short {return Err(ShimError::value("At least 6 points required for conversion"));}
    Ok(if changed {FINISHED}else{CANCELLED})
}

macro_rules! ops {
    ($($id:literal => [$($key:literal),*] $poll:ident $f:expr;)*)=>{
        pub(super) const OPS:&[Op]=&[$(Op{id:concat!("curve.",$id),keys:&[$($key),*],poll:$poll,run:$f}),*];
    };
}
ops! {
    "draw"=>["stroke","error_threshold","corner_angle","fit_method","use_cyclic","wait_for_input"] curve_poll |e,k,t,_|super::curve_draw::draw(e,k,t,false);
    "cyclic_toggle"=>["direction"] poll |e,k,t,_| edit_points(e,k,t,"cyclic_toggle");
    "de_select_first"=>[] curve_poll |e,k,t,_| edit_points(e,k,t,"de_select_first");
    "de_select_last"=>[] curve_poll |e,k,t,_| edit_points(e,k,t,"de_select_last");
    "handle_type_set"=>["type"] curve_poll |e,k,t,_| edit_points(e,k,t,"handle_type_set");
    "hide"=>["unselected"] poll |e,k,t,_| edit_points(e,k,t,"hide");
    "reveal"=>["select"] poll |e,k,t,_| edit_points(e,k,t,"reveal");
    "select_all"=>["action"] poll |e,k,t,_| edit_points(e,k,t,"select_all");
    "select_linked"=>[] poll |e,k,t,_| edit_points(e,k,t,"select_linked");
    "select_more"=>[] poll |e,k,t,_| edit_points(e,k,t,"select_more");
    "select_less"=>[] poll |e,k,t,_| edit_points(e,k,t,"select_less");
    "select_nth"=>["nth","skip","offset"] poll |e,k,t,_| advanced_selection(e,k,t,"select_nth");
    "select_random"=>["ratio","seed","action"] poll |e,k,t,_| advanced_selection(e,k,t,"select_random");
    "select_row"=>[] surface_poll |e,k,t,_| advanced_selection(e,k,t,"select_row");
    "select_similar"=>["type","compare","threshold"] poll |e,k,t,_| advanced_selection(e,k,t,"select_similar");
    "match_texture_space"=>[] texture_poll |e,_,t,_| { e.legacy_match_texture_space(target(e,t)?.1)?; Ok(FINISHED) };
    "select_next"=>[] curve_poll |e,k,t,_| edit_points(e,k,t,"select_next");
    "select_previous"=>[] curve_poll |e,k,t,_| edit_points(e,k,t,"select_previous");
    "shade_flat"=>[] poll |e,k,t,_| edit_points(e,k,t,"shade_flat");
    "shade_smooth"=>[] poll |e,k,t,_| edit_points(e,k,t,"shade_smooth");
    "radius_set"=>["radius"] poll |e,k,t,_| edit_points(e,k,t,"radius_set");
    "spline_weight_set"=>["weight"] poll |e,k,t,_| edit_points(e,k,t,"spline_weight_set");
    "tilt_clear"=>[] curve_poll |e,k,t,_| edit_points(e,k,t,"tilt_clear");
    "switch_direction"=>[] poll |e,k,t,_| edit_points(e,k,t,"switch_direction");
    "normals_make_consistent"=>["calc_length"] curve_poll |e,k,t,_| edit_points(e,k,t,"normals_make_consistent");
    "smooth"=>[] poll |e,k,t,_| edit_points(e,k,t,"smooth");
    "smooth_radius"=>[] poll |e,k,t,_| edit_points(e,k,t,"smooth_radius");
    "smooth_tilt"=>[] poll |e,k,t,_| edit_points(e,k,t,"smooth_tilt");
    "smooth_weight"=>[] poll |e,k,t,_| edit_points(e,k,t,"smooth_weight");
    "delete"=>["type"] poll |e,k,t,_| split_delete(e,k,t,"delete");
    "dissolve_verts"=>[] curve_poll |e,k,t,_| split_delete(e,k,t,"dissolve_verts");
    "duplicate"=>[] poll |e,k,t,_| split_delete(e,k,t,"duplicate");
    "duplicate_move"=>["CURVE_OT_duplicate","TRANSFORM_OT_translate"] poll |e,k,t,_| split_delete(e,k,t,"duplicate_move");
    "split"=>[] poll |e,k,t,_| split_delete(e,k,t,"split");
    "spin"=>["center","axis"] surface_poll |e,k,t,_| spin(e,k,t);
    "decimate"=>["ratio"] curve_poll |e,k,t,_| {
        let (_,cu)=target(e,t)?;
        let ratio=number(k,"ratio",1.,0.,1.)?;
        if ratio<1. {
            protect_keys(e,cu)?;
            for h in e.collection_items(cu,"splines")? {e.legacy_decimate_spline(cu,h,ratio)?;}
        }
        Ok(FINISHED)
    };
    "separate"=>[] poll |e,k,t,_| split_delete(e,k,t,"separate");
    "extrude"=>["mode"] poll |e,k,t,_| extrude(e,k,t,"extrude");
    "extrude_move"=>["CURVE_OT_extrude","TRANSFORM_OT_translate"] poll |e,k,t,_| extrude(e,k,t,"extrude_move");
    "vertex_add"=>["location"] curve_poll |e,k,t,_| extrude(e,k,t,"vertex_add");
    "subdivide"=>["number_cuts"] poll |e,k,t,_| subdivide(e,k,t);
    "make_segment"=>[] poll |e,k,t,_| segment(e,k,t);
    "spline_type_set"=>["type","use_handles"] curve_poll |e,k,t,_| spline_type(e,k,t);
}

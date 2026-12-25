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
        if prop=="DIRECTION" {return Err(ShimError::unsupported("'type' = 'DIRECTION' requires legacy NURBS and Bézier normal matching"));}
        if !splines.iter().any(|(_,s)|selected(s)) {return Err(ShimError::value("no control point selected"));}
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
                        "GREATER"=>references.first().is_some_and(|&r|value>r-threshold),
                        "LESS"=>references.last().is_some_and(|&r|value<r+threshold),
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
            let d=usize::from(dir=="CYCLIC_V");
            if s.size[d]>1 {s.flags[d]^=1;recalc=true;changed=true;}
        }
        if (op=="shade_flat"||op=="shade_smooth") && any && s.smooth != (op=="shade_smooth") {
            s.smooth=op=="shade_smooth";
            e.set_bool(h,"use_smooth",s.smooth)?;
            continue;
        }
        let cyclic=s.flags[0]&1!=0;
        let grid=s.size[1]>1;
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
                "normals_make_consistent" if s.kind==1 && chosen=>{
                    let a=previous.map(|i|initial[i].co);
                    let b=next.map(|i|initial[i].co);
                    let tangent=match (a,b) {(Some(a),Some(b))=>(p.co-a).normalize_or_zero()+(b-p.co).normalize_or_zero(),(Some(a),None)=>p.co-a,(None,Some(b))=>b-p.co,_=>Vec3::ZERO}.normalize_or_zero();
                    if tangent!=Vec3::ZERO {
                        let [left,right]=p.handles.map(|h|h.distance(p.co));
                        let [left,right]=if calc_length {
                            [a.map_or_else(||b.map_or(left,|v|v.distance(p.co)/3.),|v|v.distance(p.co)/3.),b.map_or_else(||a.map_or(right,|v|v.distance(p.co)/3.),|v|v.distance(p.co)/3.)]
                        } else {[left,right]};
                        p.handles=[p.co-tangent*left,p.co+tangent*right];
                    }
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
    Ok(if op=="switch_direction"&&!changed {CANCELLED}else{FINISHED})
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
fn runs(s:&Spline,select:bool)->Vec<Vec<Point>> {
    let mut runs=Vec::new();
    for items in s.points.chunk_by(|a,b|a.selected()==b.selected()) {
        if items[0].selected()==select {runs.push(items.to_vec());}
    }
    if runs.len()>1 && s.flags[0]&1!=0 && s.points.first().is_some_and(|p|p.selected()==select) && s.points.last().is_some_and(|p|p.selected()==select) {
        let mut joined=runs.pop().unwrap(); joined.append(&mut runs[0]); runs[0]=joined;
    }
    runs
}
fn split_delete(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (ob,data)=target(e,t)?;
    protect_keys(e,data)?;
    let del=if op=="delete" {choice(k,"type","VERT",&["VERT","SEGMENT"])?} else {"VERT"};
    let from_macro=op=="duplicate_move";
    let duplicate=op=="duplicate"||from_macro;
    let split=op=="split"||op=="separate";
    let delta=if from_macro {
        reject_extra(&nested(k,"CURVE_OT_duplicate")?,&[])?;
        let m=super::mesh_edit::object_world_dmat4(e,ob)?;
        if m.determinant()==0. {return Err(ShimError::value("curve transform is singular"))}
        m.inverse().transform_vector3(translation(k)?.as_dvec3()).as_vec3()
    }else{Vec3::ZERO};
    let handles=e.collection_items(data,"splines")?;
    let mut append=Vec::new();
    let mut changed=false;
    for h in handles {
        let mut s=e.legacy_edit_spline(h)?;
        let n=s.points.iter().filter(|p|p.selected()).count();
        if n==0 {continue}
        let all=n==s.points.len();
        if s.size[1]>1 && !all && (op=="separate"||del=="SEGMENT") {
            return Err(ShimError::unsupported("this operation requires a full selection on a surface patch"));
        }
        if duplicate || split {
            if op=="split"&&all {
                if s.size[1]==0 {s.size[1]=1;e.legacy_write_edit_spline(data,Some(h),&s,false)?;}
            } else {
                if s.size[1]>1 && !all {
                    for mut patch in surface_selection(&s)? {
                        if delta!=Vec3::ZERO {for p in &mut patch.points {p.translate(delta);}}
                        append.push(patch);
                    }
                } else {
                    for mut run in runs(&s,true) {
                        if delta!=Vec3::ZERO {for p in &mut run {p.translate(delta);}}
                        let size=if all&&s.size[1]>1 {s.size}else{[run.len(),1]};
                        append.push(subset(&s,run,Some(size)));
                    }
                }
                if op=="separate"&&all {e.legacy_spline_remove(data,h)?;}
                else {
                    for p in &mut s.points {if !p.hidden {p.select(false);}}
                    if split {s.size[1]=s.size[1].max(1);}
                    e.legacy_write_edit_spline(data,Some(h),&s,false)?;
                }
                changed=true;
            }
        } else if all {e.legacy_spline_remove(data,h)?;changed=true;}
        else {
            if s.size[1]>1 {
                let [u,v]=s.size;
                let rows=(0..v).filter(|&r| s.points[r*u..(r+1)*u].iter().all(|p|p.selected())).collect::<Vec<_>>();
                let cols=(0..u).filter(|&c| (0..v).all(|r|s.points[r*u+c].selected())).collect::<Vec<_>>();
                let (points,size)=if rows.len()*u==n {
                    (s.points.chunks_exact(u).enumerate().filter(|(r,_)|!rows.contains(r)).flat_map(|(_,row)|row.iter().copied()).collect(),[u,v-rows.len()])
                } else if cols.len()*v==n {
                    (s.points.iter().copied().enumerate().filter_map(|(i,p)|(!cols.contains(&(i%u))).then_some(p)).collect(),[u-cols.len(),v])
                } else {return Err(ShimError::unsupported("'type' = 'VERT' requires complete surface rows or columns"))};
                let result=subset(&s,points,Some(size));
                e.legacy_write_edit_spline(data,Some(h),&result,true)?;
            } else if del=="SEGMENT" {
                let mut pieces=Vec::new(); let mut part=Vec::new();
                for (i,p) in s.points.iter().copied().enumerate() {
                    if i>0 && p.selected() && s.points[i-1].selected() {pieces.push(std::mem::take(&mut part));}
                    part.push(p);
                }
                pieces.push(part);
                if pieces.len()==1 {continue}
                for (i,piece) in pieces.into_iter().enumerate() {
                    let piece=subset(&s,piece,None);
                    if i==0 {e.legacy_write_edit_spline(data,Some(h),&piece,true)?;}else{append.push(piece);}
                }
            } else {
                let points=s.points.iter().copied().filter(|p|!p.selected()).collect();
                e.legacy_write_edit_spline(data,Some(h),&subset(&s,points,None),true)?;
            }
            changed=true;
        }
    }
    let dest=if op=="separate" {
        if append.is_empty(){return Ok(CANCELLED)}
        let copy=e.object_copy_linked(ob)?;
        let new_data=e.copy_id(data)?;
        e.legacy_spline_clear(new_data)?;
        e.set_ptr(copy,"data",Some(new_data))?;
        e.set_i32(copy,"mode",0)?;
        new_data
    }else{data};
    for s in append {e.legacy_write_edit_spline(dest,None,&s,false)?;}
    Ok(if !changed && op=="delete" {CANCELLED}else{FINISHED})
}

fn surface_extrude_layer(s:&mut Spline)->Rna<bool> {
    let [u,v]=s.size;
    if s.kind!=4 || u==0 || v==0 {return Ok(false);}
    let mut u_counts=vec![0;u];
    let mut v_counts=vec![0;v];
    for (i,p) in s.points.iter().enumerate().filter(|(_,p)|p.selection[0]) {
        let _=p;
        u_counts[i%u]+=1;
        v_counts[i/u]+=1;
    }
    let layout=|counts:&[usize],full:usize|->Rna<_>{
        let mut runs=Vec::new();
        let mut start=0;
        let mut partial=None;
        let all=counts.iter().all(|&n|n==full);
        for run in counts.chunk_by(|a,b|a==b) {
            let end=start+run.len();
            let is_full=run[0]==full;
            if !is_full && partial.replace(run[0]).is_some_and(|n|n!=run[0]) {
                return Err(ShimError::unsupported("surface extrusion requires regular selections along U and V"));
            }
            runs.push((start,end-1,is_full));
            start=end;
        }
        if let Some(first)=runs.first().copied() {
            if first.2 && (counts.len()==1 || !all && first.1>0) {runs.insert(0,(0,0,false));}
        }
        if let Some(last)=runs.last().copied() {
            if last.2 && !all && last.0<last.1 && last.1+1==counts.len() {runs.push((last.1,last.1,false));}
        }
        // Intervals overlap at the extruded boundary. Unselected runs keep the
        // outer copy; selected runs keep the copy that the transform will move.
        for j in 1..runs.len() {
            if runs[j].2 {runs[j-1].1=runs[j].0;}
            else {runs[j].0=runs[j-1].1;}
        }
        if runs.len()==1 {runs[0].2=false;}
        Ok(runs)
    };
    let u_ranges=layout(&u_counts,v)?;
    let v_ranges=if u==1 || v==1 && u_counts.iter().any(|&n|n!=v) {vec![(0,0,false)]}else{layout(&v_counts,u)?};
    if u_ranges.len()==1&&v_ranges.len()==1{return Ok(false);}
    let size=[u+u_ranges.len()-1,v+v_ranges.len()-1];
    if size.iter().any(|&n|n>i16::MAX as usize) || size[0]*size[1]>100_000 {
        return Err(ShimError::range("surface extrusion exceeds the control point budget"));
    }
    let mut points=Vec::with_capacity(size[0]*size[1]);
    for (first,last,row_select) in v_ranges {
        for row in first..=last {
            for &(first,last,column_select) in &u_ranges {
                for col in first..=last {
                    let mut p=s.points[row*u+col];
                    p.select(row_select||column_select);
                    points.push(p);
                }
            }
        }
    }
    s.points=points;
    if v==1&&size[1]>1 {s.order[1]=2;}
    s.size=size;
    Ok(true)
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
    let center=inverse.transform_point3(vec("center")?.as_dvec3());
    let axis=vec("axis")?.normalize_or_zero();
    let rotate=if axis==Vec3::ZERO {glam::DMat4::IDENTITY}
        else{glam::DMat4::from_axis_angle(axis.as_dvec3(),std::f64::consts::FRAC_PI_4)};
    let rotate=inverse*rotate*world;
    let q=std::f64::consts::SQRT_2;
    let scale=[q,q.recip()].map(|s|inverse*glam::DMat4::from_scale(glam::DVec3::new(s,s,1.))*world);
    let mut changed=false;
    for h in e.collection_items(cu,"splines")? {
        let mut s=e.legacy_edit_spline(h)?;
        if !selected(&s){continue;}
        let mut complete=true;
        for i in 0..7 {
            if !surface_extrude_layer(&mut s)? {complete=false;break;}
            for p in s.points.iter_mut().filter(|p|p.selection[0]) {
                p.co=(center+scale[i%2].transform_vector3(rotate.transform_vector3(p.co.as_dvec3()-center))).as_vec3();
                p.nurbs_weight*=if i%2==0{std::f32::consts::FRAC_1_SQRT_2}else{std::f32::consts::SQRT_2};
            }
        }
        if complete {
            s.order[1]=3;
            s.flags[1]|=7;
            e.legacy_write_edit_spline(cu,Some(h),&s,true)?;
            changed=true;
        }
    }
    Ok(if changed {FINISHED}else{CANCELLED})
}

fn extrude(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (ob,data)=target(e,t)?;
    protect_keys(e,data)?;
    let inside=if op=="extrude_move"{nested(k,"CURVE_OT_extrude")?}else{Map::new()};
    reject_extra(&inside,&["mode"])?;
    choice(if op=="extrude_move"{&inside}else{k},"mode","TRANSLATION",&["TRANSLATION"])?;
    let matrix=super::mesh_edit::object_world_dmat4(e,ob)?;
    if matrix.determinant()==0. {return Err(ShimError::value("curve transform is singular"))}
    let handles=e.collection_items(data,"splines")?;
    let location=if op=="vertex_add" {
        let p=match super::vector3(k,"location")? {
            Some(value)=>value,
            None=>json!(e.value(e.active_scene()?)?.floats::<3>("cursor.location")),
        };
        Some(matrix.inverse().transform_point3(serde_json::from_value::<[f64;3]>(p).map_err(|e|ShimError::value(e.to_string()))?.into()).as_vec3())
    }else{None};
    let mut delta=if op=="extrude_move"{matrix.inverse().transform_vector3(translation(k)?.as_dvec3()).as_vec3()}else{Vec3::ZERO};
    let mut edits=Vec::new();
    let mut center=Vec3::ZERO;
    let mut total=0;
    for h in handles {
        let s=e.legacy_edit_spline(h)?;
        if !selected(&s) {continue}
        if s.size[1]>1 {return Err(ShimError::unsupported("extruding a surface row or column is not supported"));}
        if s.flags[0]&1!=0 {continue}
        let mut points=s.points.clone();
        let align_ends=if location.is_some()&&s.kind==1&&points.len()>1 {
            let len=points.len();
            [
                points[0].selected()&&!points[1].selected()&&points[0].handle_types==[3;2],
                points[len-1].selected()&&!points[len-2].selected()&&points[len-1].handle_types==[3;2],
            ]
        }else{[false;2]};
        if s.points[0].selected() && s.points.len()>1 {points.insert(0,s.points[0]);points[usize::from(!s.points[1].selected())].select(false);}
        if s.points.last().unwrap().selected() {
            let i=points.len()-1;
            points.push(points[i]);
            if s.points.len()==1||!s.points[s.points.len()-2].selected(){points[i].select(false)}else{points[i+1].select(false)}
        }
        for p in &points {if p.selected(){center+=p.co;total+=1;}}
        edits.push((h,subset(&s,points,None),align_ends));
    }
    if let Some(location)=location {
        if total>0 {delta=location-center/(total as f32);}
        else {
            let s=Spline{kind:1,size:[1,0],flags:[0,0],order:[0,0],resolution:[12,12],material:0,smooth:true,points:vec![Point{co:location,handles:[location;2],handle_types:[1,1],selection:[true;3],hidden:false,nurbs_weight:1.,radius:1.,tilt:0.,softbody_weight:1.}]};
            e.legacy_write_edit_spline(data,None,&s,false)?;
            return Ok(FINISHED);
        }
    }
    for (h,mut s,align_ends) in edits {
        for p in &mut s.points {if p.selected(){p.translate(delta);}}
        let last=s.points.len()-1;
        for (i,align) in align_ends.into_iter().enumerate() {
            if align {
                let index=if i==0 {0}else{last};
                let center=s.points[index].co;
                let direction=if i==0 {s.points[1].co-center}else{center-s.points[last-1].co};
                let handle=direction/2.5614;
                s.points[index].handles=[center-handle,center+handle];
            }
        }
        e.legacy_write_edit_spline(data,Some(h),&s,true)?;
    }
    Ok(FINISHED)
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
        let interpolate=|a:Point,b:Point,u:f32| Point {
            co:a.co.lerp(b.co,u),handles:[Vec3::ZERO;2],handle_types:[0;2],selection:[true;3],hidden:false,
            nurbs_weight:a.nurbs_weight+(b.nurbs_weight-a.nurbs_weight)*u,
            radius:a.radius+(b.radius-a.radius)*u,tilt:a.tilt+(b.tilt-a.tilt)*u,
            softbody_weight:a.softbody_weight+(b.softbody_weight-a.softbody_weight)*u,
        };
        if sizes[1]>1 {
            if !s.points.iter().all(|p|p.selected()) {return Err(ShimError::unsupported("subdividing a partially selected surface patch is not supported"));}
            let [u,v]=sizes;
            let width=(u-1)*(cuts+1)+1;
            let height=(v-1)*(cuts+1)+1;
            let mut points=Vec::new();
            for j in 0..height {for i in 0..width {
                let (x,y)=(i/(cuts+1),j/(cuts+1));
                let (a,b)=((i%(cuts+1)) as f32/(cuts+1) as f32,(j%(cuts+1)) as f32/(cuts+1) as f32);
                let (x2,y2)=((x+1).min(u-1),(y+1).min(v-1));
                points.push(interpolate(interpolate(s.points[y*u+x],s.points[y*u+x2],a),interpolate(s.points[y2*u+x],s.points[y2*u+x2],a),b));
            }}
            let mut result=subset(&s,points,Some([width,height]));result.flags=s.flags;
            e.legacy_write_edit_spline(data,Some(h),&result,true)?;
        } else {
            let n=s.points.len();let cyclic=s.flags[0]&1!=0;
            let mut points=vec![s.points[0]];
            let steps=if cyclic{n}else{n-1};
            for i in 0..steps {
                let (a,mut b)=(s.points[i],s.points[(i+1)%n]);
                if a.selected()&&b.selected() {
                    let (mut p0,mut p1,mut p2,p3)=(a.co,a.handles[1],b.handles[0],b.co);
                    for cut in 0..cuts {
                        let u=1./(cuts+1-cut) as f32;
                        let mut x=interpolate(a,b,(cut+1) as f32/(cuts+1) as f32);
                        if bezier {
                            let (ab,bc,cd)=(p0.lerp(p1,u),p1.lerp(p2,u),p2.lerp(p3,u));
                            let (r,s)=(ab.lerp(bc,u),bc.lerp(cd,u));
                            x.co=r.lerp(s,u);x.handles=[r,s];x.handle_types=a.handle_types;
                            let prev=points.last_mut().unwrap();prev.handles[1]=ab;
                            (p0,p1,p2)=(x.co,s,cd);
                        }
                        points.push(x);
                    }
                    if bezier {b.handles[0]=p2;}
                }
                if i+1<n {points.push(b);}else if bezier{points[0].handles[0]=b.handles[0];}
            }
            if points.len()!=n {
                let mut result=subset(&s,points,None);result.flags=s.flags;
                e.legacy_write_edit_spline(data,Some(h),&result,false)?;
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
    let ty=match choice(k,"type","POLY",&["POLY","BEZIER","NURBS"])? {"POLY"=>0,"BEZIER"=>1,_=>4};
    for h in e.collection_items(data,"splines")? {
        let mut s=e.legacy_edit_spline(h)?;
        if !selected(&s)||s.kind==ty {continue}
        if s.size[1]>1 {return Err(ShimError::unsupported("converting a surface patch spline type is not supported"));}
        if ty==4&&s.kind==1&&use_handles {
            s.points=s.points.iter().copied().flat_map(|p|[Point{co:p.handles[0],..p},p,Point{co:p.handles[1],..p}]).collect();
        }
        for p in &mut s.points {
            let chosen=p.selected();p.select(chosen);
            if s.kind==1&&ty!=1 {p.nurbs_weight=1.;p.tilt=0.;}
            else if ty==1 {p.handles=[p.co;2];p.handle_types=[1;2];}
        }
        s.kind=ty;s.size=[s.points.len(),usize::from(ty!=1)];
        if ty==4 {s.order[0]=4.min(s.size[0] as i64);s.flags[0]|=2;}
        e.legacy_write_edit_spline(data,Some(h),&s,true)?;
    }
    Ok(FINISHED)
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

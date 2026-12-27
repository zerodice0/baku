//! Background editing for Curves objects, with attribute-preserving point maps.
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, count, number};
use super::armature_edit::{CANCELLED, FINISHED, boolean, nested, reject_extra, translation};
use super::blender_random::{BlenderRandom, seed};
use ba_core::dom::{Kind, api_mesh_triangles, geom::TriBvh};
use glam::{EulerRot, Quat, Vec3};

const SELECTION: &str = ".selection";
const LEFT: &str = ".selection_handle_left";
const RIGHT: &str = ".selection_handle_right";
const STEMS: [&str;3] = [SELECTION,LEFT,RIGHT];

type Sample=(usize,usize,f32);
type Span=(usize,Vec<Sample>,bool);

fn target(e:&NativeEngine,t:&Targets)->Rna<(Handle,Handle)> {
    let o=t.active(e).ok_or_else(||ShimError::invalid("no active Curves object"))?;
    let h=e.ptr(o,"data")?.ok_or_else(||ShimError::invalid("no Curves data"))?;
    Ok((o,h))
}
fn hair(e:&NativeEngine,t:&Targets)->bool{
    target(e,t).is_ok_and(|(o,h)|e.value(o).is_ok_and(|v|v.int("type")==27&&v.ptr("id.lib")==0)
        && e.value(h).is_ok_and(|v|v.ty()=="Curves"&&v.ptr("id.lib")==0))
}
fn edit_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{mode=="EDIT"&&hair(e,t)}
pub(super) fn selection_poll(e:&NativeEngine,t:&Targets,_:&str)->bool{
    t.active(e).is_some_and(|ob|e.value(ob).is_ok_and(|v|v.int("type")==27))
}
fn point_selection_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{
    selection_poll(e,t,mode) && target(e,t).is_ok_and(|(_,h)|e.value(h).is_ok_and(|v|v.int("selection_domain")==0))
}
fn editable_curves(e:&NativeEngine,t:&Targets)->Rna<Vec<(Handle,Handle)>>{
    let mut seen=std::collections::HashSet::new();
    let mut out=Vec::new();
    for ob in t.active(e).into_iter().chain(t.selected(e)?) {
        let v=e.value(ob)?;
        if v.int("type")==27 && v.int("mode")&(1|(1<<12))!=0
            && let Some(h)=e.ptr(ob,"data")?
            && e.value(h)?.ptr("id.lib")==0 && seen.insert(h.old())
        {out.push((ob,h));}
    }
    Ok(out)
}
fn sculpt_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{matches!(mode,"OBJECT"|"EDIT"|"SCULPT_CURVES")&&hair(e,t)}
fn primitive_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{mode=="EDIT"&&hair(e,t)}
fn selection_storage_type(e:&NativeEngine,h:Handle,name:&str)->Rna<Option<i64>>{
    Ok(e.value(h)?.array("geometry.attribute_storage.dna_attributes")
        .find(|a|a.string("name")==name).map(|a|a.int("data_type")))
}
fn has_attr(e:&NativeEngine,h:Handle,name:&str)->Rna<bool>{
    Ok(selection_storage_type(e,h,name)?.is_some())
}
fn get_positions(e:&NativeEngine,h:Handle,name:&str,n:usize)->Rna<Vec<Vec3>>{
    if n==0 {return Ok(Vec::new())}
    if !has_attr(e,h,name)?{return Ok(vec![Vec3::ZERO;n])}
    let floats=e.curves_attribute_get_floats(h,name,3)?;
    if floats.len()==3 {return Ok(vec![Vec3::new(floats[0],floats[1],floats[2]);n])}
    if floats.len()!=3*n {return Err(ShimError::value(format!("'{name}' has an invalid position count")))}
    Ok(floats.chunks_exact(3).map(|p|Vec3::new(p[0],p[1],p[2])).collect())
}
fn put_positions(e:&mut NativeEngine,h:Handle,name:&str,points:&[Vec3])->Rna<()>{
    let flat:Vec<_>=points.iter().flat_map(|v|v.to_array()).collect();
    e.curves_attribute_set_floats(h,name,"POINT",3,&flat)
}
struct Selection {
    offsets:Vec<usize>,
    per_curve:bool,
    main:Vec<u8>,
    handles:[Option<Vec<u8>>;2],
}
impl Selection{
    fn read(e:&NativeEngine,h:Handle)->Rna<Self>{
        let offsets=e.api_curves_offsets(h)?;
        let per_curve=e.value(h)?.int("selection_domain")==4;
        let domain=if per_curve{"CURVE"}else{"POINT"};
        let main=e.curves_int_attribute(h,SELECTION,domain,1)?;
        let handle=|name|if has_attr(e,h,name)?{e.curves_int_attribute(h,name,domain,1).map(Some)}else{Ok(None)};
        Ok(Self{offsets,per_curve,main,handles:[handle(LEFT)?,handle(RIGHT)?]})
    }
    fn points(&self,i:usize)->std::ops::Range<usize>{self.offsets[i]..self.offsets[i+1]}
    fn point(&self,c:usize,p:usize)->bool {
        let i=if self.per_curve{c}else{p};
        self.main[i]!=0||self.handles.iter().flatten().any(|v|v[i]!=0)
    }
    fn curve(&self,i:usize)->bool{self.points(i).any(|p|self.point(i,p))}
    fn write(&self,e:&mut NativeEngine,h:Handle,values:Vec<u8>)->Rna<()> {
        for (j,name) in [LEFT,RIGHT].into_iter().enumerate(){if self.handles[j].is_some(){e.curves_bool_attribute_set(h,name,self.per_curve,values.clone())?;}}
        e.curves_bool_attribute_set(h,SELECTION,self.per_curve,values)
    }
}
fn select(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
    let objects=editable_curves(e,t)?;
    let action=if op=="select_all" {choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?}else{""};
    let mut work=Vec::with_capacity(objects.len());
    let mut any=false;
    for (_,h) in objects {
        let sel=Selection::read(e,h)?;
        any|=sel.main.iter().chain(sel.handles.iter().flatten().flatten()).any(|&v|v!=0);
        work.push((h,sel));
    }
    let action=if action=="TOGGLE" {if any{"DESELECT"}else{"SELECT"}}else{action};
    for (h,sel) in work {select_one(e,k,h,sel,op,action)?;}
    Ok(FINISHED)
}

fn select_one(e:&mut NativeEngine,k:&Map<String,Value>,h:Handle,sel:Selection,op:&str,action:&str)->Rna<&'static str>{
    if op=="set_selection_domain" {
        let as_curves=choice(k,"domain","POINT",&["POINT","CURVE"])?=="CURVE";
        if as_curves==sel.per_curve{return Ok(FINISHED)}
        let values=|input:&[u8]|if as_curves {(0..sel.offsets.len()-1).map(|i|u8::from(sel.points(i).all(|p|input[p]!=0))).collect()}
            else {(0..sel.offsets.len()-1).flat_map(|i|std::iter::repeat_n(input[i],sel.points(i).len())).collect()};
        for (name,column) in [(SELECTION,Some(&sel.main)),(LEFT,sel.handles[0].as_ref()),(RIGHT,sel.handles[1].as_ref())] {
            let Some(column)=column else{continue;};
            let ty=selection_storage_type(e,h,name)?;
            if ty==Some(5) {
                let mut input=e.curves_attribute_get_floats(h,name,1)?;
                if input.len()==1 {input.resize(column.len(),input[0]);}
                let out=if as_curves {(0..sel.offsets.len()-1).map(|i|{
                    let r=sel.points(i);input[r.clone()].iter().sum::<f32>()/r.len().max(1) as f32
                }).collect::<Vec<_>>()}else{
                    (0..sel.offsets.len()-1).flat_map(|i|std::iter::repeat_n(input[i],sel.points(i).len())).collect()
                };
                e.curves_attribute_set_floats(h,name,if as_curves{"CURVE"}else{"POINT"},1,&out)?;
            }else if ty.is_some() {e.curves_bool_attribute_set(h,name,as_curves,values(column))?;}
        }
        e.set_str(h,"selection_domain",if as_curves{"CURVE"}else{"POINT"})?;
        return Ok(FINISHED);
    }
    if op=="select_random" {
        let mut rng=BlenderRandom::new(seed(k)?);
        let probability=number(k,"probability",0.5,0.,1.)?;
        let mut sample=vec![0;sel.main.len()];
        for value in &mut sample{*value=u8::from(rng.probability()<probability);}
        for (name,chosen) in [LEFT,RIGHT].into_iter().zip(&sel.handles){
            if let Some(chosen)=chosen {
                e.curves_bool_attribute_set(h,name,sel.per_curve,chosen.iter().zip(&sample).map(|(a,b)|a&b).collect())?;
            }
        }
        e.curves_bool_attribute_set(h,SELECTION,sel.per_curve,sel.main.iter().zip(sample).map(|(a,b)|a&b).collect())?;
        return Ok(FINISHED);
    }
    if sel.per_curve&&op!="select_all" {return Err(ShimError::unsupported("this selection operator needs POINT selection domain"));}
    if op=="select_all" {
        let bezier=e.curves_int_attribute(h,"curve_type","CURVE",0)?.contains(&2);
        for (name,column) in [(SELECTION,&sel.main),(LEFT,sel.handles[0].as_ref().unwrap_or(&sel.main)),
            (RIGHT,sel.handles[1].as_ref().unwrap_or(&sel.main))].into_iter().take(if bezier{3}else{1}) {
            if action=="SELECT" {
                if has_attr(e,h,name)? {e.curves_remove_attribute(h,name,false)?;}
            }else if selection_storage_type(e,h,name)?==Some(5) {
                let mut values=e.curves_attribute_get_floats(h,name,1)?;
                if values.len()==1 {values.resize(column.len(),values[0]);}
                if action=="INVERT" {for value in &mut values {*value=1.-*value;}}
                else {values.fill(0.);}
                e.curves_attribute_set_floats(h,name,if sel.per_curve{"CURVE"}else{"POINT"},1,&values)?;
            }else{
                let values=column.iter().map(|&v|u8::from(action=="INVERT"&&v==0)).collect();
                e.curves_bool_attribute_set(h,name,sel.per_curve,values)?;
            }
        }
        return Ok(FINISHED);
    }
    let start=count(k,"amount_start",0,0,i32::MAX as u32)?;
    let end=count(k,"amount_end",1,0,i32::MAX as u32)?;
    let cycles=e.curves_int_attribute(h,"cyclic","CURVE",0)?;
    let values:Vec<_>={
        let mut values=Vec::with_capacity(sel.main.len());
        for (i,&cyclic) in cycles.iter().enumerate() {
            let r=sel.points(i);let linked=sel.curve(i);
            for p in r.clone(){
                let selected=sel.point(i,p);
                let left=if p>r.start{sel.point(i,p-1)}else{cyclic!=0&&sel.point(i,r.end-1)};
                let right=if p+1<r.end{sel.point(i,p+1)}else{cyclic!=0&&sel.point(i,r.start)};
                let on=match op{
                    "select_linked"=>linked,
                    "select_less"=>selected&&left&&right,
                    "select_more"=>selected||left||right,
                    "select_ends"=>selected&&(p-r.start<start||r.end-1-p<end),
                    _=>unreachable!(),
                };
                values.push(u8::from(on));
            }
        }
        values
    };
    sel.write(e,h,values)?;
    Ok(FINISHED)
}
fn get_sample(i:usize)->Sample{(i,i,0.)}
fn catmull(a:Vec3,b:Vec3,c:Vec3,d:Vec3,t:f32)->Vec3 {
    b+0.5*t*(c-a+t*(2.*a-5.*b+4.*c-d+t*(3.*(b-c)+d-a)))
}
fn split_curves(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    for (ob,h) in editable_curves(e,t)? {
        if e.value(h)?.int("selection_domain")==0 {topology_one(e,k,ob,h,"split")?;}
    }
    Ok(FINISHED)
}
fn topology(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (ob,h)=target(e,t)?;
    topology_one(e,k,ob,h,op)
}
fn topology_one(e:&mut NativeEngine,k:&Map<String,Value>,ob:Handle,h:Handle,op:&str)->Rna<&'static str> {
    let sel=Selection::read(e,h)?;
    let picked=(0..sel.offsets.len()-1).any(|i|sel.curve(i));
    if op=="separate"&&!picked{return Ok(CANCELLED)}
    let cyclic=e.curves_int_attribute(h,"cyclic","CURVE",0)?;
    let kinds=e.curves_int_attribute(h,"curve_type","CURVE",0)?;
    let mut pieces:Vec<Span>=Vec::new();
    let mut second:Vec<Span>=Vec::new();
    let mut values=Vec::new();
    let mut new_cyclic=Vec::new();
    let duplicate=matches!(op,"duplicate"|"duplicate_move");
    let extrude=matches!(op,"extrude"|"extrude_move");
    let cuts=if op=="subdivide"{count(k,"number_cuts",1,1,1000)?}else{0};
    let split=matches!(op,"split"|"separate");
    if extrude&&sel.per_curve{return Err(ShimError::unsupported("extruding needs POINT selection domain"))}
    let selection_changed=duplicate||extrude||split;
    for (i,&cycle) in cyclic.iter().enumerate(){
        let r=sel.points(i);
        let make=|seq:std::ops::Range<usize>|seq.map(get_sample).collect::<Vec<_>>();
        let flags=|p:usize|sel.point(i,p);
        if duplicate||split {
            let all=r.clone().all(flags);
            let mut run=Vec::new();
            for p in r.clone(){
                if flags(p){run.push(get_sample(p));}
                else if !run.is_empty(){second.push((i,std::mem::take(&mut run),false));}
            }
            if !run.is_empty(){second.push((i,run,false));}
            if op=="split"||op=="separate" {
                if op=="split"{
                    for piece in second.drain(..){new_cyclic.push(u8::from(all&&cycle!=0));values.extend(std::iter::repeat_n(1,if sel.per_curve{1}else{piece.1.len()}));pieces.push(piece);}
                }
                if all {continue}
            }
            pieces.push((i,make(r.clone()),false));new_cyclic.push(cycle);
            values.extend(std::iter::repeat_n(0,if sel.per_curve{1}else{r.len()}));
        } else if extrude {
            let mut out=Vec::new();
            for p in r.clone(){
                let on=flags(p);
                let left=p>r.start&&flags(p-1);
                let right=p+1<r.end&&flags(p+1);
                let isolated=on&&!left&&!right;
                if on&&!left&&(!isolated||p+1<r.end||r.len()==1) {
                    out.push(get_sample(p));
                    values.push(u8::from(isolated&&p==r.start));
                }
                out.push(get_sample(p));
                values.push(u8::from(on&&(left||right||p>r.start&&p+1<r.end)));
                if on&&!right&&(!isolated||p>r.start) {
                    out.push(get_sample(p));
                    values.push(u8::from(isolated&&p+1==r.end));
                }
            }
            if cycle!=0&&sel.curve(i){return Err(ShimError::unsupported("extruding a cyclic curve is not supported"))}
            pieces.push((i,out,false));
        } else if op=="delete" {
            let remaining:Vec<_>=r.clone().filter(|&p|!flags(p)).map(get_sample).collect();
            if !remaining.is_empty(){pieces.push((i,remaining,false));}
        } else if op=="switch_direction" {
            let reverse=sel.curve(i);
            let mut points=make(r);
            if reverse {points.reverse()}
            pieces.push((i,points,reverse));
        } else if op=="subdivide"{
            let mut points=Vec::new();
            for p in r.clone(){
                points.push(get_sample(p));
                let next=if p+1<r.end {Some(p+1)}else if cycle!=0{Some(r.start)}else{None};
                if let Some(next)=next.filter(|&b|flags(p)&&flags(b)){
                    if kinds[i]>1 {return Err(ShimError::unsupported("subdividing Bezier or NURBS Curves is not supported"))}
                    for cut in 1..=cuts {points.push((p,next,cut as f32/(cuts+1) as f32));}
                }
            }
            pieces.push((i,points,false));
        }
    }
    if duplicate{
        for part in second.drain(..){
            new_cyclic.push(u8::from(cyclic[part.0]!=0&&part.1.len()==sel.points(part.0).len()));
            values.extend(std::iter::repeat_n(1,if sel.per_curve{1}else{part.1.len()}));
            pieces.push(part);
        }
    }
    if op=="separate"{
        let copy=e.object_copy_linked(ob)?;
        let data=e.copy_id(h)?;
        e.set_ptr(copy,"data",Some(data))?;
        e.set_i32(copy,"mode",0)?;
        e.curves_copy_point_map(data,&second)?;
        // Blender's point copy always writes `cyclic` on the new curves.
        let kept=second.iter().map(|(i,points,_)|u8::from(cyclic[*i]!=0&&points.len()==sel.points(*i).len())).collect();
        e.curves_bool_attribute_set(data,"cyclic",true,kept)?;
        if e.object_selected(ob)? {e.set_object_selected(copy,true)?;}
    }
    let transform=matches!(op,"duplicate_move"|"extrude_move");
    let delta=if transform {
        reject_extra(&nested(k,if duplicate{"CURVES_OT_duplicate"}else{"CURVES_OT_extrude"})?,&[])?;
        let world=super::mesh_edit::object_world_dmat4(e,ob)?;
        if world.determinant()==0. {return Err(ShimError::value("Curves transform is singular"))}
        world.inverse().transform_vector3(translation(k)?.as_dvec3()).as_vec3()
    }else{Vec3::ZERO};
    let override_coords=if cuts!=0&&pieces.iter().any(|(_,p,_)|p.iter().any(|(a,b,_)|a!=b)){
        let coords=get_positions(e,h,"position",*sel.offsets.last().unwrap())?;
        Some(pieces.iter().flat_map(|(i,points,_)|points.iter().map({let coords=&coords;let r=sel.points(*i);let cycle=cyclic[*i]!=0;let kind=kinds[*i];move |&(a,b,t)|{
            if a==b{coords[a]}else if kind==1{coords[a].lerp(coords[b],t)}else{
                let prev=if a>r.start{a-1}else if cycle{r.end-1}else{a};
                let next=if b+1<r.end{b+1}else if cycle{r.start}else{b};
                catmull(coords[prev],coords[a],coords[b],coords[next],t)
            }
        }})).collect::<Vec<_>>())
    }else{None};
    let identity=pieces.len()==sel.offsets.len()-1&&pieces.iter().enumerate().all(|(i,(from,points,reversed))|
        i==*from&&!*reversed&&points.len()==sel.points(i).len()&&points.iter().zip(sel.points(i)).all(|(&(a,b,_),j)|a==j&&b==j));
    if !identity{e.curves_copy_point_map(h,&pieces)?;}
    if let Some(coords)=override_coords{put_positions(e,h,"position",&coords)?;}
    if (split&&!pieces.is_empty())||(duplicate&&has_attr(e,h,"cyclic")?){
        e.curves_bool_attribute_set(h,"cyclic",true,new_cyclic)?;
    }
    if selection_changed {
        if delta==Vec3::ZERO {sel.write(e,h,std::mem::take(&mut values))?;}
        else {sel.write(e,h,values.clone())?;}
    }
    if delta!=Vec3::ZERO {
        let n=e.curves_point_count(h)?;
        for field in ["position","handle_left","handle_right"]{
            if !has_attr(e,h,field)?{continue}
            let mut coords=get_positions(e,h,field,n)?;
            let mut offset=0;
            for (c,(_,points,_)) in pieces.iter().enumerate(){
                for p in offset..offset+points.len(){if values[if sel.per_curve{c}else{p}]!=0{coords[p]+=delta;}}
                offset+=points.len();
            }
            put_positions(e,h,field,&coords)?;
        }
    }
    Ok(FINISHED)
}
fn catmull_handles(points:&[Vec3],i:usize,cyclic:bool)->[Vec3;2]{
    let p=points[i];
    let n=points.len();
    let prior=if i>0||cyclic {points[(i+n-1)%n]}else{p};
    let next=if i+1<n||cyclic {points[(i+1)%n]}else{p};
    let tangent=(next-prior)/6.;
    [p-tangent,p+tangent]
}

fn nurbs_bezier(points:&[Vec3],mode:u8,cyclic:bool)->Vec<(usize,Vec3,[Vec3;2])> {
    let one_to_one=mode<=1;
    let n=if one_to_one {if cyclic {points.len()}else{points.len().saturating_sub(2).max(1)}}
        else{(points.len()+1)/3};
    if n<=1 {return points.first().map(|&p|vec![(0,p,[p;2])]).unwrap_or_default();}
    let mut hull=points.to_vec();
    if cyclic&&one_to_one {hull.extend_from_slice(&points[..2]);}
    let mut flat=Vec::with_capacity(2*n);
    let periodic=mode==0 || cyclic&&one_to_one;
    if one_to_one {
        if periodic {flat.push(hull[1]+(hull[0]-hull[1])/3.);}
        else {flat.extend([2.*hull[0]-hull[1],hull[1]]);}
        let segments=hull.len()-1;
        for i in 1..segments-1 {
            let mid=(segments-1) as f32*0.5;
            let divisor=if periodic {3}else{(mid+1.-(i as f32-mid).abs()).min(3.) as usize};
            let displacement=(hull[i+1]-hull[i])/divisor as f32;
            flat.push(hull[i]+displacement);
            if divisor==3 {flat.push(hull[i]+2.*displacement);}
        }
        let [before,last]=[hull[segments-1],hull[segments]];
        if periodic {flat.push(before+(last-before)/3.);}
        else {flat.extend([before,2.*last-before]);}
    }else{
        flat.extend(hull.iter().enumerate().filter_map(|(i,&p)|(i%3!=1).then_some(p)));
        if hull.len()%3==2 {flat.push(2.*hull[hull.len()-1]-hull[hull.len()-2]);}
    }
    flat.chunks_exact(2).take(n).enumerate().map(|(i,handles)|{
        let source=match mode {
            0=>(i+1)%points.len(),
            1 if i==0=>0,
            1 if i+1==n=>points.len()-1,
            1=>(i+1).min(points.len()-1),
            _=>3*i+1,
        };
        let p=if one_to_one {handles[0].lerp(handles[1],0.5)}else{points[source]};
        (source,p,[handles[0],handles[1]])
    }).collect()
}

fn convert_curve_types(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    let ty=match choice(k,"type","POLY",&["CATMULL_ROM","POLY","BEZIER","NURBS"])?{
        "POLY"=>1,"BEZIER"=>2,"NURBS"=>3,_=>0,
    };
    let handles=boolean(k,"use_handles",false)?;
    for (_,h) in editable_curves(e,t)? {
        let sel=Selection::read(e,h)?;
        let count=sel.offsets.len()-1;
        let points=sel.offsets[count];
        let mut kinds=e.curves_int_attribute(h,"curve_type","CURVE",0)?;
        let picked=(0..count).filter(|&i|kinds[i]!=ty as u8 && sel.curve(i)).collect::<Vec<_>>();
        if picked.is_empty(){continue;}
        let complex=ty>=2 || handles && picked.iter().any(|&i|kinds[i]==2);
        if complex {
            let cyclic=e.curves_int_attribute(h,"cyclic","CURVE",0)?;
            let modes=e.curves_int_attribute(h,"knots_mode","CURVE",0)?;
            let mut order=e.curves_int_attribute(h,"nurbs_order","CURVE",4)?;
            let pos=get_positions(e,h,"position",points)?;
            let left=get_positions(e,h,"handle_left",points)?;
            let right=get_positions(e,h,"handle_right",points)?;
            let handle_types=[e.curves_int_attribute(h,"handle_type_left","POINT",0)?,
                e.curves_int_attribute(h,"handle_type_right","POINT",0)?];
            let weights=if e.value(h)?.array("geometry.attribute_storage.dna_attributes").any(|a|a.string("name")=="nurbs_weight") {
                let mut values=e.curves_attribute_get_floats(h,"nurbs_weight",1)?;
                if values.len()==1 {values.resize(points,values[0]);}
                values
            }else{Vec::new()};
            let mut knots=modes.clone();
            let mut maps=Vec::with_capacity(count);
            let mut out=Vec::with_capacity(points);
            let mut out_l=Vec::new();
            let mut out_r=Vec::new();
            let mut types=[Vec::new(),Vec::new()];
            let mut out_weights=Vec::with_capacity(weights.len());
            let bezier=ty==2||(0..count).any(|i|kinds[i]==2&&picked.binary_search(&i).is_err());
            for i in 0..count {
                let range=sel.points(i);
                let selected=picked.binary_search(&i).is_ok();
                let mut map=Vec::new();
                let mut append=|source,p,handles:[Vec3;2],kind:[u8;2],weight:f32|{
                    map.push(get_sample(source));out.push(p);
                    if bezier {
                        out_l.push(handles[0]);out_r.push(handles[1]);
                        types[0].push(kind[0]);types[1].push(kind[1]);
                    }
                    if !weights.is_empty(){out_weights.push(weight);}
                };
                if selected && ty==2 {
                    if kinds[i]==3 {
                        for (j,p,handle) in nurbs_bezier(&pos[range.clone()],modes[i],cyclic[i]!=0) {
                            append(range.start+j,p,handle,[3;2],1.);
                        }
                    }else{
                        for (j,p) in range.clone().enumerate() {
                            let coords=&pos[range.clone()];
                            let c=pos[p];
                            let (handle,kind)=if kinds[i]==0 {
                                (catmull_handles(coords,j,cyclic[i]!=0),3)
                            }else{
                                let before=if p>range.start{pos[p-1]}else if cyclic[i]!=0{pos[range.end-1]}else{c};
                                let after=if p+1<range.end{pos[p+1]}else if cyclic[i]!=0{pos[range.start]}else{c};
                                ([c.lerp(before,1./3.),c.lerp(after,1./3.)],2)
                            };
                            append(p,c,handle,[kind;2],1.);
                        }
                    }
                }else{
                    let triple=selected && handles && (kinds[i]==2 || ty==3&&kinds[i]==0);
                    if selected && ty==3 {
                        order[i]=4;
                        knots[i]=if triple{2}else{u8::from(cyclic[i]==0)};
                    }
                    for (j,p) in range.clone().enumerate() {
                        if triple {
                            let [l,r]=if kinds[i]==2 {[left[p],right[p]]}
                                else{catmull_handles(&pos[range.clone()],j,cyclic[i]!=0)};
                            for c in [l,pos[p],r] {append(p,c,[Vec3::ZERO;2],[0;2],1.);}
                        }else{
                            let weight=if selected {1.}else{weights.get(p).copied().unwrap_or(1.)};
                            append(p,pos[p],[left[p],right[p]],[handle_types[0][p],handle_types[1][p]],weight);
                        }
                    }
                }
                maps.push((i,map,false));
            }
            if maps.iter().zip(sel.offsets.windows(2)).any(|((_,map,_),offsets)|{
                map.len()!=offsets[1]-offsets[0]||map.iter().enumerate().any(|(i,&(j,_,_))|j!=offsets[0]+i)
            }) {e.curves_copy_point_map(h,&maps)?;}
            put_positions(e,h,"position",&out)?;
            if bezier {
                put_positions(e,h,"handle_left",&out_l)?;
                put_positions(e,h,"handle_right",&out_r)?;
                for (name,values) in ["handle_type_left","handle_type_right"].into_iter().zip(types) {
                    e.curves_attribute_set_i8(h,name,false,values)?;
                }
            }
            if ty==3 {
                e.curves_attribute_set_i8(h,"knots_mode",true,knots)?;
                e.curves_attribute_set_i8(h,"nurbs_order",true,order)?;
            }
            if !out_weights.is_empty(){e.curves_attribute_set_floats(h,"nurbs_weight","POINT",1,&out_weights)?;}
        }
        e.api_curves_set_types(h,ty,Some(&picked))?;
        for i in picked {kinds[i]=ty as u8;}
        if !kinds.contains(&2) {
            for name in ["handle_left","handle_right","handle_type_left","handle_type_right",LEFT,RIGHT] {
                if has_attr(e,h,name)?{e.curves_remove_attribute(h,name,false)?;}
            }
        }
        if !kinds.contains(&3) {
            for name in ["nurbs_order","knots_mode","nurbs_weight"] {
                if has_attr(e,h,name)?{e.curves_remove_attribute(h,name,false)?;}
            }
        }
    }
    Ok(FINISHED)
}

fn align_handles(point:Vec3,handles:[Vec3;2])->[Vec3;2]{
    let [a,b]=handles.map(|h|h-point);
    let [la,lb]=[a.length(),b.length()];
    match (la==0.,lb==0.) {
        (true,true)=>handles,
        (true,false)=>[point-b,handles[1]],
        (false,true)=>[handles[0],point-a],
        (false,false)=>{
            let dir=a/la+b/lb;
            let len=dir.length();
            if len<=0.0001*(la+lb){return handles;}
            let dir=dir/len;
            [point+(a-dir*a.dot(dir)).normalize_or_zero()*la,
                point+(b-dir*b.dot(dir)).normalize_or_zero()*lb]
        }
    }
}

fn set_handles(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    if t.invoked(){return Ok("INTERFACE");}
    let destination=choice(k,"type","AUTO",&["AUTO","VECTOR","ALIGN","FREE_ALIGN","TOGGLE_FREE_ALIGN"])?;
    for (_,h) in editable_curves(e,t)? {
        let sel=Selection::read(e,h)?;
        let fields=["handle_type_left","handle_type_right"];
        let mut types=[e.curves_int_attribute(h,fields[0],"POINT",0)?,e.curves_int_attribute(h,fields[1],"POINT",0)?];
        for i in 0..sel.offsets.len()-1 {
            for p in sel.points(i) {
                let k=if sel.per_curve{i}else{p};
                for (side,values) in types.iter_mut().enumerate(){
                    if sel.main[k]!=0 || sel.handles[side].as_ref().is_none_or(|s|s[k]!=0) {
                        values[p]=match destination{
                            "AUTO"=>1,"VECTOR"=>2,"ALIGN"=>3,
                            "TOGGLE_FREE_ALIGN" if values[p]==0=>3,_=>0,
                        };
                    }
                }
            }
        }
        let kinds=e.curves_int_attribute(h,"curve_type","CURVE",0)?;
        if kinds.contains(&2) && has_attr(e,h,"handle_left")? && has_attr(e,h,"handle_right")? {
            let n=*sel.offsets.last().unwrap();
            let positions=get_positions(e,h,"position",n)?;
            let (mut left,mut right)=(get_positions(e,h,"handle_left",n)?,get_positions(e,h,"handle_right",n)?);
            let cyclic=e.curves_int_attribute(h,"cyclic","CURVE",0)?;
            let mut changed=[false;2];
            for (i,_) in kinds.into_iter().enumerate().filter(|&(_,kind)|kind==2) {
                let range=sel.points(i);
                let begin=range.start;
                let end=range.end;
                let wraps=cyclic[i]!=0;
                for p in range {
                    let position=positions[p];
                    let ty=[types[0][p],types[1][p]];
                    let before=[left[p],right[p]];
                    let mut handles=before;
                    if end-begin>1 {
                        let prev=if p>begin{positions[p-1]}else if wraps{positions[end-1]}else{2.*position-positions[p+1]};
                        let next=if p+1<end{positions[p+1]}else if wraps{positions[begin]}else{2.*position-positions[p-1]};
                        super::curve_points::curve::auto_handles(position,prev,next,ty,&mut handles);
                    }
                    if ty==[3,3] {handles=align_handles(position,handles);}
                    changed[0]|=before[0]!=handles[0];changed[1]|=before[1]!=handles[1];
                    [left[p],right[p]]=handles;
                }
            }
            if changed[0]{put_positions(e,h,"handle_left",&left)?;}
            if changed[1]{put_positions(e,h,"handle_right",&right)?;}
        }
        for (field,values) in fields.into_iter().zip(types){
            e.curves_attribute_set_i8(h,field,false,values)?;
        }
    }
    Ok(FINISHED)
}

fn change(e:&mut NativeEngine,t:&Targets,op:&str)->Rna<&'static str>{
    let (ob,h)=target(e,t)?;
    if op=="sculptmode_toggle" {
        let prev=e.value(ob)?.int("mode");
        e.set_i32(ob,"mode",if prev==1<<12{0}else{1<<12})?;
        return Ok(FINISHED);
    }
    let sel=Selection::read(e,h)?;
    let picked:Vec<_>=(0..sel.offsets.len()-1).filter(|&i|sel.curve(i)).collect();
    match op{
        "cyclic_toggle"=>{
            let mut cycle=e.curves_int_attribute(h,"cyclic","CURVE",0)?;
            for i in picked {cycle[i]^=1;}
            e.curves_bool_attribute_set(h,"cyclic",true,cycle)?;
        }
        "tilt_clear"=>{
            let n=*sel.offsets.last().unwrap();
            let has_tilt=has_attr(e,h,"tilt")?;
            let chosen=picked.iter().map(|&i|sel.points(i).filter(|&point|sel.point(i,point)).count()).sum::<usize>();
            if chosen==n && has_tilt {
                e.curves_remove_attribute(h,"tilt",false)?;
            } else if chosen != 0 && chosen<n {
                let mut v=if has_tilt {e.curves_attribute_get_floats(h,"tilt",1)?} else {vec![0.;n]};
                if v.len()==1{v.resize(n,v[0]);}
                if v.len()!=n{return Err(ShimError::invalid("tilt attribute has wrong length"));}
                for i in picked{for point in sel.points(i){if sel.point(i,point){v[point]=0.;}}}
                e.curves_attribute_set_floats(h,"tilt","POINT",1,&v)?;
            }
        }
        _=>unreachable!(),
    }
    Ok(FINISHED)
}
fn primitive(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,circle:bool)->Rna<&'static str>{
    let (ob,h)=target(e,t)?;
    let size=number(k,"radius",1.,0.,f32::MAX.into())?;
    let place=super::curve_primitives::placement(e,k,t)?;
    let parse=|value:Option<Value>,def:Vec3|->Rna<Vec3>{value.map(|x|serde_json::from_value::<[f32;3]>(x).map(Vec3::from).map_err(|e|ShimError::value(e.to_string()))).transpose().map(|v|v.unwrap_or(def))};
    let rotation=parse(place.rotation,Vec3::ZERO)?;
    let scale=parse(place.scale,Vec3::ONE)?;
    let cursor=Vec3::from(e.value(e.active_scene()?)?.floats::<3>("cursor.location"));
    let location=parse(place.location,cursor)?;
    let q=Quat::from_euler(EulerRot::XYZEx,rotation.x,rotation.y,rotation.z);
    let world=super::mesh_edit::object_world_dmat4(e,ob)?;
    if world.determinant()==0.{return Err(ShimError::value("Curves object transform is singular"));}
    let inverse=world.inverse();
    let to_local=|v:Vec3| inverse.transform_point3((q*(v*size*scale)+location).as_dvec3()).as_vec3();
    let points=if circle{
        let sides=[-Vec3::X,Vec3::Y,Vec3::X,-Vec3::Y];
        sides.into_iter().map(|p|{let tangent=Vec3::new(p.y,-p.x,0.)*0.5521252;[p-tangent,p,p+tangent]}).collect::<Vec<_>>()
    }else{vec![[Vec3::new(-1.5,-0.5,0.),-Vec3::X,Vec3::new(-0.5,0.5,0.)],[Vec3::ZERO,Vec3::X,Vec3::X*2.]]};
    let old_points=e.curves_point_count(h)?;
    let old_curves=e.curves_curve_count(h)?;
    let n=points.len();
    let mut coords=[get_positions(e,h,"handle_left",old_points)?,get_positions(e,h,"position",old_points)?,get_positions(e,h,"handle_right",old_points)?];
    e.api_curves_edit(h,"add",&[n],None)?;
    for (i,name) in ["handle_left","position","handle_right"].into_iter().enumerate(){
        coords[i].extend(points.iter().map(|p|to_local(p[i])));
        put_positions(e,h,name,&coords[i])?;
    }
    e.api_curves_set_types(h,2,Some(&[old_curves]))?;
    e.curves_ensure_resolution(h)?;
    if circle {let mut cyclic=e.curves_int_attribute(h,"cyclic","CURVE",0)?;cyclic[old_curves]=1;e.curves_bool_attribute_set(h,"cyclic",true,cyclic)?;}
    for name in ["handle_type_left","handle_type_right"]{
        let mut types=e.curves_int_attribute(h,name,"POINT",0)?;
        types[old_points..].fill(if circle{1}else{3});
        e.curves_attribute_set_i8(h,name,false,types)?;
    }
    let per=e.value(h)?.int("selection_domain")==4;
    if per{let mut v=vec![0;old_curves+1];v[old_curves]=1;e.curves_bool_attribute_set(h,SELECTION,true,v)?;}
    else{let mut v=vec![0;old_points+n];v[old_points..].fill(1);for name in STEMS {e.curves_bool_attribute_set(h,name,false,v.clone())?;}}
    Ok(FINISHED)
}

fn snap_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    hair(e,t)&&target(e,t).is_ok_and(|(_,h)|e.value(h).is_ok_and(|v|v.ptr("surface")!=0))
}
fn snap(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str> {
    let mode=choice(k,"attach_mode","NEAREST",&["NEAREST","DEFORM"])?;
    if mode=="DEFORM" {return Err(ShimError::unsupported("'attach_mode' = 'DEFORM' needs an existing UV attachment and inverse deformation"))}
    let (ob,h)=target(e,t)?;
    let (surface,uv_name)={
        let v=e.value(h)?;
        let uv=v.data("surface_uv_map").and_then(|s|s.split(|&c|c==0).next()).and_then(|s|std::str::from_utf8(s).ok());
        (e.ptr(h,"surface")?.ok_or_else(||ShimError::invalid("Curves has no surface"))?,uv.unwrap_or("").to_owned())
    };
    let mesh=surface_mesh(e,surface)?;
    snap_nearest(e,ob,h,surface,&mesh,&uv_name)?;
    Ok(FINISHED)
}

fn surface_mesh(e:&NativeEngine,surface:Handle)->Rna<ba_blend::mesh::Mesh>{
    let mesh=e.ptr(surface,"data")?.ok_or_else(||ShimError::invalid("surface has no mesh"))?;
    e.document().mesh(mesh.old()).map_err(|err|ShimError::value(err.to_string()))
}

fn snap_nearest(e:&mut NativeEngine,ob:Handle,h:Handle,surface:Handle,mesh:&ba_blend::mesh::Mesh,uv_name:&str)->Rna<()> {
    let uv=mesh.uv_map(uv_name).map(|v|v.values.as_ref());
    let to_surface=super::mesh_edit::object_world_dmat4(e,surface)?.inverse()*super::mesh_edit::object_world_dmat4(e,ob)?;
    let to_hair=to_surface.inverse();
    if !to_surface.is_finite()||!to_hair.is_finite(){return Err(ShimError::value("Curves to surface transform is singular"));}
    let corners=api_mesh_triangles(mesh)?;
    let coords:Vec<_>=mesh.positions.iter().map(|&p|p.map(f64::from)).collect();
    let triangles:Vec<_>=corners.iter().map(|(ids,_)|ids.map(|i|mesh.corner_verts[i] as u32)).collect();
    let tree=TriBvh::build(&coords,&triangles);
    let offsets=e.api_curves_offsets(h)?;
    let n=*offsets.last().unwrap();
    let mut points=get_positions(e,h,"position",n)?;
    let existing=has_attr(e,h,"surface_uv_coordinate")?;
    let m=offsets.len()-1;
    let mut attachments=if existing {
        let mut values=e.curves_attribute_get_floats(h,"surface_uv_coordinate",2)?;
        if values.len()==2 && m>1 {values=values.repeat(m);}
        if values.len()!=2*m{return Err(ShimError::invalid("invalid surface UV coordinate count"));}
        values
    } else {vec![0.;2*m]};
    for (i,pair) in offsets.windows(2).enumerate(){
        let root=points[pair[0]].as_dvec3();
        let Some(hit)=tree.closest_point(to_surface.transform_point3(root).to_array()) else{continue;};
        let point=glam::DVec3::from(hit.point);
        let change=(to_hair.transform_point3(point)-root).as_vec3();
        for p in &mut points[pair[0]..pair[1]]{*p+=change;}
        if let Some(uv)=uv {
            let tri=corners[hit.triangle as usize].0;
            let [a,b,c]=tri.map(|i|glam::DVec3::from(coords[mesh.corner_verts[i] as usize]));
            let (u,v,r)=(b-a,c-a,point-a);
            let common=u.dot(u)*v.dot(v)-u.dot(v).powi(2);
            let y=(v.dot(v)*r.dot(u)-u.dot(v)*r.dot(v))/common;
            let z=(u.dot(u)*r.dot(v)-u.dot(v)*r.dot(u))/common;
            let [a,b,c]=tri.map(|i|uv[i]);
            for j in 0..2 {attachments[2*i+j]=(f64::from(a[j])*(1.-y-z)+f64::from(b[j])*y+f64::from(c[j])*z) as f32;}
        }
    }
    put_positions(e,h,"position",&points)?;
    e.curves_attribute_set_floats(h,"surface_uv_coordinate","CURVE",2,&attachments)
}

fn surface_set_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).is_some_and(|h|e.value(h).is_ok_and(|v|v.int("type")==1))
}
fn surface_deform_exists(e:&NativeEngine,ob:Handle)->Rna<bool> {
    let mut trees=Vec::new();
    for modifier in e.modifiers(ob)? {
        if e.modifier_kind(modifier)?=="NODES" {
            if let Some(tree)=e.ptr(modifier,"node_group")? {trees.push(tree);}
        }
    }
    let mut visited=std::collections::HashSet::new();
    while let Some(tree)=trees.pop() {
        if !visited.insert(tree) {continue;}
        for node in e.nodes(tree)? {
            match e.value(node)?.string("idname"){
                "GeometryNodeDeformCurvesOnSurface"=>return Ok(true),
                "GeometryNodeGroup"=>if let Some(sub)=e.ptr(node,"id")? {trees.push(sub);},
                _=>{}
            }
        }
    }
    Ok(false)
}
fn surface_set(e:&mut NativeEngine,t:&Targets)->Rna<&'static str> {
    let surface=t.active(e).unwrap();
    let objects=t.selected(e)?.into_iter().filter(|&h|e.value(h).is_ok_and(|v|v.int("type")==27)).collect::<Vec<_>>();
    if objects.is_empty(){return Ok(FINISHED);}
    let mesh=surface_mesh(e,surface)?;
    let surface_data=e.ptr(surface,"data")?.unwrap();
    let uv=e.value(surface_data)?.string("active_uv_map_attribute").to_owned();
    for ob in objects {
        let h=e.ptr(ob,"data")?.ok_or_else(||ShimError::missing("Curves data"))?;
        snap_nearest(e,ob,h,surface,&mesh,&uv)?;
        if !surface_deform_exists(e,ob)? {
            let tree=e.create_node_group("Surface Deform","GeometryNodeTree")?;
            e.set_json(tree,"is_modifier",Value::Bool(true))?;
            let input=e.create_node_at(tree,"NodeGroupInput","Group Input",[-200.,0.])?;
            let output=e.create_node_at(tree,"NodeGroupOutput","Group Output",[200.,0.])?;
            let deform=e.create_node(tree,"GeometryNodeDeformCurvesOnSurface","Deform Curves on Surface")?;
            for direction in ["OUTPUT","INPUT"] {e.tree_interface_new_socket(tree,"Geometry",direction,"NodeSocketGeometry","")?;}
            let socket=|handles:Vec<Handle>|handles.first().copied().ok_or_else(||ShimError::missing("surface deformation geometry socket"));
            let a=socket(e.outputs(input)?)?;
            let b=socket(e.inputs(deform)?)?;
            let c=socket(e.outputs(deform)?)?;
            let d=socket(e.inputs(output)?)?;
            e.create_link(tree,input,a,deform,b)?;
            e.create_link(tree,deform,c,output,d)?;
            let modifier=e.create_modifier(ob,"NODES","Surface Deform")?;
            e.set_ptr(modifier,"node_group",Some(tree))?;
        }
        e.curves_set_surface(h,surface,&uv)?;
        e.set_object_parent(ob,surface,true)?;
    }
    e.set_json(surface,"add_rest_position_attribute",Value::Bool(true))?;
    Ok(FINISHED)
}

fn attribute_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    edit_poll(e,t,mode) && target(e,t).is_ok_and(|(_,h)|e.curves_has_active_attribute(h).unwrap_or(false))
}

fn attribute_set(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    let (_,h)=target(e,t)?;
    let sel=&Selection::read(e,h)?;
    let curve_mask:Vec<_>=(0..sel.offsets.len()-1).map(|i|u8::from(sel.curve(i))).collect();
    let point_mask:Vec<_>=(0..sel.offsets.len()-1).flat_map(|i|sel.points(i).map(move |p|u8::from(sel.point(i,p)))).collect();
    Ok(if e.curves_fill_active_attribute(h,&point_mask,&curve_mask,k)?{FINISHED}else{CANCELLED})
}

fn to_particle_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    target(e,t).is_ok_and(|(o,h)| e.value(o).is_ok_and(|v|v.int("type")==27)
        && e.value(h).ok().and_then(|v|v.follow("surface")).is_some_and(|v|v.int("type")==1))
}
fn to_particle(e:&mut NativeEngine,t:&Targets)->Rna<&'static str>{
    let (active,_)=target(e,t)?;
    let mut sources=vec![active];
    sources.extend(t.selected(e)?.into_iter().filter(|&o|o!=active));
    e.curves_to_particle_system(&sources)?;
    Ok(FINISHED)
}

fn particle_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {t.active(e).is_some()}
fn convert_particle(e:&mut NativeEngine,t:&Targets)->Rna<&'static str>{
    let object=t.active(e).unwrap();
    let Some(system)=e.active_particle_system(object)? else{return Ok(CANCELLED);};
    let ps=e.value(system)?;
    let part=ps.follow("part").ok_or_else(||ShimError::missing("particle settings"))?;
    let name=ps.string("name").to_owned();
    let world=super::mesh_edit::object_world_dmat4(e,object)?;
    if world.determinant()==0. {return Err(ShimError::value("particle emitter transform is singular"));}
    let mut counts=Vec::new();
    let mut positions=Vec::new();
    if part.int("type")==2 {
        let child_type=part.int("childtype");
        let parents=child_type==0 || part.int("draw")&(1<<8)!=0;
        if e.modifiers(object)?.into_iter().any(|m|e.value(m).is_ok_and(|v|v.ptr("psys")!=system.old()&&v.int("modifier.mode")&1!=0)) {
            return Err(ShimError::unsupported("particle conversion from an emitter with an evaluated modifier stack is not supported"));
        }
        let (mut data,warnings)=e.particle_frame_data(system,None)?;
        if !warnings.is_empty(){return Err(ShimError::unsupported(format!("particle path evaluation: {}",warnings.join("; "))));}
        let sampled:Vec<[f32;3]>=serde_json::from_value(data["paths"].take()).map_err(|err|ShimError::invalid(err.to_string()))?;
        let offsets:Vec<usize>=serde_json::from_value(data["offsets"].take()).map_err(|err|ShimError::invalid(err.to_string()))?;
        let indices:Vec<usize>=serde_json::from_value(data["path_indices"].take()).map_err(|err|ShimError::invalid(err.to_string()))?;
        let parent_count=data["parent_count"].as_u64().unwrap_or(0) as usize;
        let inverse=world.inverse();
        for (r,index) in offsets.windows(2).zip(indices) {
            if r[1]-r[0]>=2 && (parents || index>=parent_count) {
                counts.push(r[1]-r[0]);
                positions.extend(sampled[r[0]..r[1]].iter().map(|&p|inverse.transform_point3(Vec3::from(p).as_dvec3()).as_vec3()));
            }
        }
    }
    let scene=t.scene(e)?;
    let collection=e.ptr(e.view_layer()?,"active_layer_collection")?.and_then(|c|e.ptr(c,"collection").ok().flatten())
        .or(e.ptr(scene,"master_collection")?).ok_or_else(||ShimError::missing("active collection"))?;
    let data=e.create(Kind::Curves,&name)?;
    let new=e.create_unlinked_object(&name,Some(data))?;
    e.link_object(collection,new)?;
    e.set_json(new,"matrix_world",serde_json::json!(world.as_mat4().to_cols_array()))?;
    if !counts.is_empty(){
        e.api_curves_edit(data,"add",&counts,None)?;
        put_positions(e,data,"position",&positions)?;
    }
    e.select(&[new],Some(new))?;
    Ok(FINISHED)
}

macro_rules! ops{
    ($($id:literal => [$($key:literal),*] $poll:ident $f:expr;)*)=>{
        pub(super) const OPS:&[Op]=&[$(Op{id:concat!("curves.",$id),keys:&[$($key),*],poll:$poll,run:$f}),*];
    };
}
ops!{
    "draw"=>["stroke","error_threshold","corner_angle","fit_method","use_cyclic","wait_for_input","is_curve_2d","bezier_as_nurbs"] edit_poll |e,k,t,_|super::curve_draw::draw(e,k,t,true);
    "add_bezier"=>["radius","enter_editmode","align","location","rotation","scale"] primitive_poll |e,k,t,_|primitive(e,k,t,false);
    "add_circle"=>["radius","enter_editmode","align","location","rotation","scale"] primitive_poll |e,k,t,_|primitive(e,k,t,true);
    "cyclic_toggle"=>[] edit_poll |e,_,t,_|change(e,t,"cyclic_toggle");
    "curve_type_set"=>["type","use_handles"] edit_poll |e,k,t,_|convert_curve_types(e,k,t);
    "handle_type_set"=>["type"] edit_poll |e,k,t,_|set_handles(e,k,t);
    "tilt_clear"=>[] edit_poll |e,_,t,_|change(e,t,"tilt_clear");
    "sculptmode_toggle"=>[] sculpt_poll |e,_,t,_|change(e,t,"sculptmode_toggle");
    "delete"=>[] edit_poll |e,k,t,_|topology(e,k,t,"delete");
    "duplicate"=>[] edit_poll |e,k,t,_|topology(e,k,t,"duplicate");
    "duplicate_move"=>["CURVES_OT_duplicate","TRANSFORM_OT_translate"] edit_poll |e,k,t,_|topology(e,k,t,"duplicate_move");
    "extrude"=>[] edit_poll |e,k,t,_|topology(e,k,t,"extrude");
    "extrude_move"=>["CURVES_OT_extrude","TRANSFORM_OT_translate"] edit_poll |e,k,t,_|topology(e,k,t,"extrude_move");
    "separate"=>[] edit_poll |e,k,t,_|topology(e,k,t,"separate");
    "split"=>[] point_selection_poll |e,k,t,_|split_curves(e,k,t);
    "subdivide"=>["number_cuts"] edit_poll |e,k,t,_|topology(e,k,t,"subdivide");
    "switch_direction"=>[] edit_poll |e,k,t,_|topology(e,k,t,"switch_direction");
    "select_all"=>["action"] selection_poll |e,k,t,_|select(e,k,t,"select_all");
    "select_ends"=>["amount_start","amount_end"] point_selection_poll |e,k,t,_|select(e,k,t,"select_ends");
    "select_less"=>[] point_selection_poll |e,k,t,_|select(e,k,t,"select_less");
    "select_more"=>[] point_selection_poll |e,k,t,_|select(e,k,t,"select_more");
    "select_random"=>["probability","seed"] selection_poll |e,k,t,_|select(e,k,t,"select_random");
    "snap_curves_to_surface"=>["attach_mode"] snap_poll |e,k,t,_|snap(e,k,t);
    "surface_set"=>[] surface_set_poll |e,_,t,_|surface_set(e,t);
    "attribute_set"=>["value_float","value_float_vector_2d","value_float_vector_3d","value_float_vector_4d","value_int","value_int_vector_2d","value_color","value_bool"] attribute_poll |e,k,t,_|attribute_set(e,k,t);
    "convert_from_particle_system"=>[] particle_poll |e,_,t,_|convert_particle(e,t);
    "convert_to_particle_system"=>[] to_particle_poll |e,_,t,_|to_particle(e,t);
    "select_linked"=>[] point_selection_poll |e,k,t,_|select(e,k,t,"select_linked");
    "set_selection_domain"=>["domain"] selection_poll |e,k,t,_|select(e,k,t,"set_selection_domain");
}

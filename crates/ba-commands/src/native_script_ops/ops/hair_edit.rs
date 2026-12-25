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
fn sculpt_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{matches!(mode,"OBJECT"|"EDIT"|"SCULPT_CURVES")&&hair(e,t)}
fn primitive_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool{mode=="EDIT"&&hair(e,t)}
fn has_attr(e:&NativeEngine,h:Handle,name:&str)->Rna<bool>{
    Ok(e.value(h)?.array("geometry.attribute_storage.dna_attributes").any(|a|a.string("name")==name))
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
        let handle=|name|if !per_curve&&has_attr(e,h,name)?{e.curves_int_attribute(h,name,domain,1).map(Some)}else{Ok(None)};
        Ok(Self{offsets,per_curve,main,handles:[handle(LEFT)?,handle(RIGHT)?]})
    }
    fn points(&self,i:usize)->std::ops::Range<usize>{self.offsets[i]..self.offsets[i+1]}
    fn point(&self,c:usize,p:usize)->bool {
        if self.per_curve {self.main[c]!=0} else {self.main[p]!=0||self.handles.iter().flatten().any(|v|v[p]!=0)}
    }
    fn curve(&self,i:usize)->bool{self.points(i).any(|p|self.point(i,p))}
    fn write(&self,e:&mut NativeEngine,h:Handle,values:Vec<u8>)->Rna<()> {
        for (j,name) in [LEFT,RIGHT].into_iter().enumerate(){if self.handles[j].is_some(){e.curves_bool_attribute_set(h,name,false,values.clone())?;}}
        e.curves_bool_attribute_set(h,SELECTION,self.per_curve,values)
    }
}
fn select(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
    let (_,h)=target(e,t)?;
    let sel=Selection::read(e,h)?;
    if op=="set_selection_domain" {
        let as_curves=choice(k,"domain","POINT",&["POINT","CURVE"])?=="CURVE";
        if as_curves==sel.per_curve{return Ok(FINISHED)}
        if sel.handles.iter().any(Option::is_some) {
            return Err(ShimError::unsupported(format!("'domain' = 'CURVE' with separate Bézier handle selection attributes")));
        }
        let values:Vec<_>=if as_curves {(0..sel.offsets.len()-1).map(|i|u8::from(sel.points(i).all(|p|sel.main[p]!=0))).collect()}
            else {(0..sel.offsets.len()-1).flat_map(|i| std::iter::repeat_n(sel.main[i],sel.points(i).len())).collect()};
        e.set_str(h,"selection_domain",if as_curves{"CURVE"}else{"POINT"})?;
        if has_attr(e,h,SELECTION)? { e.curves_bool_attribute_set(h,SELECTION,as_curves,values)?; }
        return Ok(FINISHED);
    }
    if op=="select_random" {
        let mut rng=BlenderRandom::new(seed(k)?);
        let probability=number(k,"probability",0.5,0.,1.)?;
        let mut sample=vec![0;sel.main.len()];
        for value in &mut sample{*value=u8::from(rng.probability()<probability);}
        for (name,chosen) in [LEFT,RIGHT].into_iter().zip(&sel.handles){
            if let Some(chosen)=chosen {
                e.curves_bool_attribute_set(h,name,false,chosen.iter().zip(&sample).map(|(a,b)|a&b).collect())?;
            }
        }
        e.curves_bool_attribute_set(h,SELECTION,sel.per_curve,sel.main.iter().zip(sample).map(|(a,b)|a&b).collect())?;
        return Ok(FINISHED);
    }
    if sel.per_curve&&op!="select_all" {return Err(ShimError::unsupported("this selection operator needs POINT selection domain"));}
    let action=if op=="select_all" {choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?}else{""};
    let toggle=!sel.main.iter().any(|&i|i!=0)&&!sel.handles.iter().flatten().flatten().any(|&i|i!=0);
    let start=count(k,"amount_start",0,0,i32::MAX as u32)?;
    let end=count(k,"amount_end",1,0,i32::MAX as u32)?;
    let cycles=e.curves_int_attribute(h,"cyclic","CURVE",0)?;
    let values:Vec<_>=if sel.per_curve {
        sel.main.iter().map(|&x|u8::from(match action{"SELECT"=>true,"DESELECT"=>false,"INVERT"=>x==0,_=>toggle})).collect()
    } else {
        let mut values=Vec::with_capacity(sel.main.len());
        for (i,&cyclic) in cycles.iter().enumerate() {
            let r=sel.points(i);let linked=sel.curve(i);
            for p in r.clone(){
                let selected=sel.point(i,p);
                let left=if p>r.start{sel.point(i,p-1)}else{cyclic!=0&&sel.point(i,r.end-1)};
                let right=if p+1<r.end{sel.point(i,p+1)}else{cyclic!=0&&sel.point(i,r.start)};
                let on=match op{
                    "select_all"=>match action{"SELECT"=>true,"DESELECT"=>false,"INVERT"=>!selected,_=>toggle},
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
fn topology(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str> {
    let (ob,h)=target(e,t)?;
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
fn change(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,op:&str)->Rna<&'static str>{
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
        "curve_type_set"=>{
            let ty=match choice(k,"type","POLY",&["CATMULL_ROM","POLY","BEZIER","NURBS"])?{"POLY"=>1,"BEZIER"=>2,"NURBS"=>3,_=>0};
            let current=e.curves_int_attribute(h,"curve_type","CURVE",0)?;
            let handles=boolean(k,"use_handles",false)?;
            if picked.iter().any(|&i|current[i]==2&&handles&&ty!=2 || current[i]!=2&&ty==2 || current[i]!=3&&ty==3) {
                return Err(ShimError::unsupported("converting Curves with generated control handles or NURBS knots is not supported"));
            }
            e.api_curves_set_types(h,ty,Some(&picked))?;
        }
        "handle_type_set"=>{
            let ty=choice(k,"type","AUTO",&["AUTO","VECTOR","ALIGN","FREE_ALIGN","TOGGLE_FREE_ALIGN"])?;
            let kinds=e.curves_int_attribute(h,"curve_type","CURVE",0)?;
            if picked.iter().any(|&i|kinds[i]==2){return Err(ShimError::unsupported(format!("'type' = '{ty}' would recompute Bezier handles")))}
            for field in ["handle_type_left","handle_type_right"]{
                let default=match ty{"AUTO"=>1,"VECTOR"=>2,"ALIGN"|"TOGGLE_FREE_ALIGN"=>3,_=>0};
                let mut vals=e.curves_int_attribute(h,field,"POINT",if ty=="TOGGLE_FREE_ALIGN"{0}else{default})?;
                for &i in &picked {
                    for point in sel.points(i) {
                        vals[point]=if ty=="TOGGLE_FREE_ALIGN"&&vals[point]==3 {0}else{default};
                    }
                }
                e.curves_attribute_set_i8(h,field,false,vals)?;
            }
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
    let place=super::Placement::of(k)?;
    let parse=|value:Option<Value>,def:Vec3|->Rna<Vec3>{value.map(|x|serde_json::from_value::<[f32;3]>(x).map(Vec3::from).map_err(|e|ShimError::value(e.to_string()))).transpose().map(|v|v.unwrap_or(def))};
    let rotation=parse(place.rotation,Vec3::ZERO)?;
    let scale=parse(place.scale,Vec3::ONE)?;
    let cursor=Vec3::from(e.value(e.active_scene()?)?.floats::<3>("cursor.location"));
    let location=parse(place.location,cursor)?;
    let q=Quat::from_euler(EulerRot::XYZ,rotation.x,rotation.y,rotation.z);
    let world=super::mesh_edit::object_world_dmat4(e,ob)?;
    if world.determinant()==0.{return Err(ShimError::value("Curves object transform is singular"));}
    let to_local=|v:Vec3| world.inverse().transform_point3((q*(v*size*scale)+location).as_dvec3()).as_vec3();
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
    "cyclic_toggle"=>[] edit_poll |e,k,t,_|change(e,k,t,"cyclic_toggle");
    "curve_type_set"=>["type","use_handles"] edit_poll |e,k,t,_|change(e,k,t,"curve_type_set");
    "handle_type_set"=>["type"] edit_poll |e,k,t,_|change(e,k,t,"handle_type_set");
    "tilt_clear"=>[] edit_poll |e,k,t,_|change(e,k,t,"tilt_clear");
    "sculptmode_toggle"=>[] sculpt_poll |e,k,t,_|change(e,k,t,"sculptmode_toggle");
    "delete"=>[] edit_poll |e,k,t,_|topology(e,k,t,"delete");
    "duplicate"=>[] edit_poll |e,k,t,_|topology(e,k,t,"duplicate");
    "duplicate_move"=>["CURVES_OT_duplicate","TRANSFORM_OT_translate"] edit_poll |e,k,t,_|topology(e,k,t,"duplicate_move");
    "extrude"=>[] edit_poll |e,k,t,_|topology(e,k,t,"extrude");
    "extrude_move"=>["CURVES_OT_extrude","TRANSFORM_OT_translate"] edit_poll |e,k,t,_|topology(e,k,t,"extrude_move");
    "separate"=>[] edit_poll |e,k,t,_|topology(e,k,t,"separate");
    "split"=>[] edit_poll |e,k,t,_|topology(e,k,t,"split");
    "subdivide"=>["number_cuts"] edit_poll |e,k,t,_|topology(e,k,t,"subdivide");
    "switch_direction"=>[] edit_poll |e,k,t,_|topology(e,k,t,"switch_direction");
    "select_all"=>["action"] edit_poll |e,k,t,_|select(e,k,t,"select_all");
    "select_ends"=>["amount_start","amount_end"] edit_poll |e,k,t,_|select(e,k,t,"select_ends");
    "select_less"=>[] edit_poll |e,k,t,_|select(e,k,t,"select_less");
    "select_more"=>[] edit_poll |e,k,t,_|select(e,k,t,"select_more");
    "select_random"=>["probability","seed"] edit_poll |e,k,t,_|select(e,k,t,"select_random");
    "snap_curves_to_surface"=>["attach_mode"] snap_poll |e,k,t,_|snap(e,k,t);
    "surface_set"=>[] surface_set_poll |e,_,t,_|surface_set(e,t);
    "attribute_set"=>["value_float","value_float_vector_2d","value_float_vector_3d","value_float_vector_4d","value_int","value_int_vector_2d","value_color","value_bool"] attribute_poll |e,k,t,_|attribute_set(e,k,t);
    "convert_from_particle_system"=>[] particle_poll |e,_,t,_|convert_particle(e,t);
    "convert_to_particle_system"=>[] to_particle_poll |e,_,t,_|to_particle(e,t);
    "select_linked"=>[] edit_poll |e,k,t,_|select(e,k,t,"select_linked");
    "set_selection_domain"=>["domain"] edit_poll |e,k,t,_|select(e,k,t,"set_selection_domain");
}

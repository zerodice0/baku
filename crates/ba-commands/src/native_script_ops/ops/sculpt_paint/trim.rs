use super::*;
use ba_core::bmesh::{Mesh,attrs::{AttrElem,DomainAttr}};
use glam::{Vec2,Vec3};

fn report_error(message:impl Into<String>)->ShimError {
    use ba_core::dom::{BA_ERR_BLENDER,RNA_ERROR};
    ShimError::new(BA_ERR_BLENDER,RNA_ERROR,format!("Error: {}",message.into()))
}

fn pair(k:&Keywords,key:&str)->Rna<Vec2> {
    let Some(a)=k.get(key)else{return Ok(Vec2::ZERO);};
    let a=a.as_array().filter(|a|a.len()==2).ok_or_else(||ShimError::rna_type(format!("'{key}' expects two coordinates")))?;
    let co=|i:usize|a[i].as_f64().filter(|v|v.is_finite()).map(|v|v as i32 as f32)
        .ok_or_else(||ShimError::rna_type(format!("'{key}' expects two coordinates")));
    Ok(Vec2::new(co(0)?,co(1)?))
}

fn project_line(view:&gesture::View,a:Vec2,b:Vec2,bounds:(Vec3,Vec3),segment:bool,flip:bool)->Vec<Vec2> {
    let Some(dir)=(b-a).try_normalize()else{return vec![a,b,b,a];};
    let (min,max)=bounds;
    let mut lo=Vec2::splat(f32::INFINITY);
    let mut hi=Vec2::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let p=Vec3::from_array(std::array::from_fn(|j|if i&(1<<j)==0{min[j]}else{max[j]}));
        let clip=view.screen(p);
        if clip.w<=f32::EPSILON{continue;}
        let p=view.pixel(clip).as_ivec2().as_vec2();
        lo=lo.min(p);hi=hi.max(p);
    }
    let extent=if lo.is_finite()&&hi.is_finite(){2.*lo.distance(hi)}else{2.*view.size.length()};
    let (a,b)=if segment{(a,b)}else{(a-dir*extent,b+dir*extent)};
    let side=Vec2::new(dir.y,-dir.x)*if flip{-extent}else{extent};
    vec![a,b,b+side,a+side]
}

pub(super) fn run<const SHAPE:u8>(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    if t.invoked() && !topology::visible(e,h){return Ok("CANCELLED");}
    if topology::dynamic(e,h) {
        return Err(report_error("Not supported in dynamic topology mode"));
    }
    if e.sculpt_uses_multires(h)? {
        return Err(report_error("Not supported in multi-resolution mode"));
    }
    let view=gesture::View::from_context(e,t,h)?;
    let mut bmesh=e.bmesh_read(h)?;
    if bmesh.faces.is_empty(){return Ok("CANCELLED");}
    // The boolean carries the selection of the source elements.
    e.mesh_edit_selection(h)?.attach(&mut bmesh);
    let cursor_depth=operator_bool(k,"use_cursor_depth",false)?;
    let surface=choice(k,"trim_orientation","VIEW",&["VIEW","SURFACE"])?=="SURFACE";
    let fixed=choice(k,"trim_extrude_mode","FIXED",&["FIXED","PROJECT"])?=="FIXED";
    let solver=choice(k,"trim_solver","MANIFOLD",&["EXACT","FLOAT","MANIFOLD"])?;
    let operation=choice(k,"trim_mode","DIFFERENCE",&["DIFFERENCE","UNION","JOIN"])?;
    let operation=if SHAPE==2{"DIFFERENCE"}else{operation};
    operator_bool(k,"use_front_faces_only",false)?;
    let event=if t.invoked(){filters::event_points(t)?}else{Vec::new()};
    let modal=t.member_value("event").and_then(|v|v.get("modal_action")).and_then(Value::as_str);
    if modal==Some("CANCEL"){return Ok("CANCELLED");}
    if t.invoked() && event.len()<2{return Ok("RUNNING_MODAL");}
    let mouse=event.first().copied().map_or_else(||pair(k,"location"),Ok)?;
    let integer=|key|operator_int(k,key,0).map(|x|x as f32);
    let mut screen=match SHAPE {
        0=>{
            operator_bool(k,"wait_for_input",true)?;
            let (x,y)=if t.invoked(){
                let end=*event.last().unwrap();
                (mouse.min(end),mouse.max(end))
            }else{
                (Vec2::new(integer("xmin")?,integer("ymin")?),Vec2::new(integer("xmax")?,integer("ymax")?))
            };
            vec![y,Vec2::new(y.x,x.y),x,Vec2::new(x.x,y.y)]
        }
        2=>{
            let (a,b)=if t.invoked(){(mouse,*event.last().unwrap())}else{
                (Vec2::new(integer("xstart")?,integer("ystart")?),Vec2::new(integer("xend")?,integer("yend")?))
            };
            let Some(bounds)=e.sculpt_surface_bounds(h)?else{return Ok("CANCELLED");};
            project_line(&view,a,b,bounds,operator_bool(k,"use_limit_to_segment",false)?,operator_bool(k,"flip",false)?)
        }
        _=>{
            if SHAPE==1 {
                operator_bool(k,"use_smooth_stroke",false)?;
                number(k,"smooth_stroke_factor",0.75,0.5,0.99)?;
                operator_int(k,"smooth_stroke_radius",35)?;
            }
            if t.invoked(){event}else{
                let Some(path)=k.get("path")else{return Ok("CANCELLED");};
                path.as_array().ok_or_else(||ShimError::rna_type("'path' expects a collection of mouse paths"))?
                    .iter().map(|p|p.as_object().ok_or_else(||ShimError::rna_type("expected a mouse path element")).and_then(|p|pair(p,"loc")))
                    .collect::<Rna<Vec<_>>>()?
            }
        }
    };
    if screen.len()<3{return Ok("CANCELLED");}
    if operation!="JOIN" && solver=="MANIFOLD" && !bmesh.trim_manifold(){
        return Err(report_error("Solver requires a manifold mesh"));
    }
    // Box and line gestures keep four corners even when empty; only drawn paths drop repeated points.
    let drawn=matches!(SHAPE,1|3);
    let mut distinct=screen.clone();
    distinct.dedup();
    if distinct.first()==distinct.last(){distinct.pop();}
    if distinct.len()<3 {
        if solver=="MANIFOLD" && operation!="JOIN"{return Err(report_error("Solver requires a manifold mesh"));}
        if drawn{return Ok("CANCELLED");}
    }
    if drawn{screen=distinct;}
    let hit=if let Some((a,b))=view.ray(mouse){e.sculpt_surface_ray_geometry(h,a,b,|p|!view.clips(p))?}else{None};
    let (hit_point,hit_normal)=hit.unwrap_or((Vec3::ZERO,Vec3::ZERO));
    let surface=surface && hit.is_some() && hit_normal!=Vec3::ZERO;
    let origin=view.world.transform_point3(hit_point);
    let normal=if surface{view.world.transform_vector3(hit_normal).normalize_or_zero()}else{-view.view_dir().normalize_or_zero()};
    let (mut front,mut back)=e.sculpt_surface_depth(h,view.world.transpose().transform_vector3(normal),normal.dot(view.world.w_axis.truncate()-origin))?;
    if cursor_depth {
        let size=brush::brush(e,t)?.and_then(|h|e.value(h).ok()).map_or(50.,|b|b.int("size") as f32);
        let center=if hit.is_some(){0.}else{(front+back)*0.5};
        let radius=view.radius(hit_point,size);
        front=center-radius;back=center+radius;
    }else{
        let pad=(back-front)*0.01+0.001;
        front-=pad;back+=pad;
    }
    let depth_on_surface=|p:Vec2|{
        let (a,b)=view.ray(p)?;
        let a=view.world.transform_point3(a);
        let d=view.world.transform_point3(b)-a;
        let dot=d.dot(normal);
        (dot!=0.).then(||a+d*(origin-a).dot(normal)/dot)
    };
    let mut points=Vec::with_capacity(screen.len()*2);
    for d in [front,back] {
        for &p in &screen {
            let world=if surface{
                let Some(q)=depth_on_surface(p)else{return Ok("CANCELLED");};
                q+normal*d
            }else if fixed{view.win_to_world(p,origin)+normal*d}
            else{view.win_to_world(p,origin+normal*d)};
            points.push(view.world_to_local.transform_point3(world).to_array());
        }
    }
    let xy=screen.iter().map(|p|p.to_array()).collect::<Vec<_>>();
    let (tris,edges)=Mesh::trim_triangles(&xy,&points).map_err(|err|report_error(err.to_string()))?;
    let sets=mesh::face_sets(e,h)?.unwrap_or_else(||vec![1;bmesh.faces.len()]);
    if !bmesh.attrs.face_attrs.iter().any(|a|a.name==".sculpt_face_set"){
        bmesh.attrs.face_attrs.push(DomainAttr{name:".sculpt_face_set".into(),data_type:3,values:sets.into_iter().map(AttrElem::Int).collect()});
    }
    let symmetry=e.value(h)?.follow("data").map_or(0,|m|m.int("symmetry")) as usize&7;
    for pass in (0..=symmetry).filter(|r|r & !symmetry==0) {
        let points=points.iter().map(|p|std::array::from_fn(|i|if pass&(1<<i)==0{p[i]}else{-p[i]})).collect::<Vec<_>>();
        let reflected;
        let tris=if pass.count_ones()%2==0{&tris}else{
            reflected=tris.iter().map(|&[a,b,c]|[a,c,b]).collect::<Vec<_>>();
            &reflected
        };
        if operation=="JOIN" {
            let start=bmesh.faces.len();
            bmesh.append_trim(&points,tris,&edges,0);
            // join_geometries gives the slotless cutter an empty material slot after the mesh's own.
            let slots=e.value(h)?.follow("data").map_or(0,|m|m.int("totcol").max(0)) as u32;
            for face in &mut bmesh.faces[start..]{face.material=slots;}
        }else {
            bmesh=bmesh.sculpt_trim(points,tris,&edges,solver,operation=="UNION",0).map_err(|err|{
                let err=err.to_string();
                if solver=="MANIFOLD" && err.contains("requires closed"){report_error("Solver requires a manifold mesh")}
                else{report_error(err)}
            })?;
        }
    }
    if let Some(sets)=bmesh.attrs.face_attrs.iter_mut().find(|a|a.name==".sculpt_face_set") {
        let max=sets.values.iter().filter_map(|&v|match v{AttrElem::Int(i)=>Some(i),_=>None}).max().unwrap_or(0);
        let id=AttrElem::Int(mesh::next_set(&[max])?);
        for set in &mut sets.values {if *set==AttrElem::Int(0){*set=id;}}
    }
    let faces=bmesh.faces.len();
    // join_geometries carries no shape keys, and the joined mesh has more vertices.
    if operation=="JOIN"{
        bmesh.attrs.shape_keys.clear();
        e.mesh_detach_shape_keys(h)?;
    }
    topology::save_bmesh(e,h,bmesh)?;
    // Blender's Exact boolean writes a material index for every result face, even when all are zero.
    if operation!="JOIN" && solver=="EXACT" && e.mesh_paint_int_column(h,"material_index",MeshAttributeDomain::Face,false)?.is_none(){
        e.mesh_attribute_set(h,"material_index",MeshAttributeDomain::Face,MeshAttributeType::Int,
            MeshAttributeValues::Ints(&vec![0;faces]))?;
    }
    Ok("FINISHED")
}
